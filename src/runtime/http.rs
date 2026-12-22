//! HTTP for the model calls and the sign-in, standard blocking I/O behind a channel.
//!
//! A model call runs in a worker thread that sends the response's lines through a channel. The agent's thread waits
//! on the channel and checks the cancel flag every 100 ms, so a person's interrupt is never stuck behind a read that
//! waits on the network. On cancel the waiting side returns; the worker ends at its next read or write.

use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The model call's error body for a 3xx answer (providers.py `_REDIRECT_ERROR`).
pub const REDIRECT_ERROR: &str = "The API returned a redirect. Configure the final API address instead.";

/// What went wrong below HTTP, in the classes the retry logic needs.
#[derive(Debug, Clone, PartialEq)]
pub enum NetError {
    /// Nothing listens at the address: ECONNREFUSED.
    Refused(String),
    /// The name could not be resolved.
    Dns(String),
    /// No answer in time.
    Timeout(String),
    /// TLS failed; `cert` when the certificate was not accepted (retrying cannot fix that).
    Tls { cert: bool, msg: String },
    /// The network is down or unreachable, a reset, or any other I/O failure.
    Other { connection: bool, msg: String },
}

impl NetError {
    /// `connection_failure`: the network itself, which can come back without a new turn.
    pub fn connection_failure(&self) -> bool {
        matches!(self, NetError::Refused(_) | NetError::Dns(_) | NetError::Other { connection: true, .. })
    }

    /// `_connection_problem`: in words rather than an error's debug text.
    pub fn describe(&self) -> String {
        match self {
            NetError::Refused(_) => "the connection was refused (is the service running at that address?)".into(),
            NetError::Dns(_) => "the service's address could not be found (DNS); check the network or api_base".into(),
            NetError::Timeout(_) => "the service did not answer in time".into(),
            NetError::Tls { msg, .. } => format!("could not reach the service: {msg}"),
            NetError::Other { msg, .. } => {
                if msg.is_empty() {
                    "the connection failed".into()
                } else {
                    format!("the connection failed ({msg})")
                }
            }
        }
    }

    pub fn message(&self) -> &str {
        match self {
            NetError::Refused(m) | NetError::Dns(m) | NetError::Timeout(m) => m,
            NetError::Tls { msg, .. } | NetError::Other { msg, .. } => msg,
        }
    }
}

fn classify_io(e: &std::io::Error) -> NetError {
    use std::io::ErrorKind as K;
    let msg = e.to_string();
    match e.kind() {
        K::ConnectionRefused => NetError::Refused(msg),
        K::TimedOut | K::WouldBlock => NetError::Timeout(msg),
        K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::NotConnected => {
            NetError::Other { connection: true, msg }
        }
        _ => classify_text(&msg, false),
    }
}

fn classify_text(msg: &str, connect: bool) -> NetError {
    let low = msg.to_lowercase();
    if low.contains("refused") || low.contains("os error 61") || low.contains("os error 111") {
        NetError::Refused(msg.into())
    } else if low.contains("timed out") || low.contains("timeout") {
        NetError::Timeout(msg.into())
    } else if low.contains("certificate") || low.contains("unknownissuer") || low.contains("invalidcertificate") {
        NetError::Tls { cert: true, msg: msg.into() }
    } else if low.contains("tls") || low.contains("handshake") {
        NetError::Tls { cert: false, msg: msg.into() }
    } else if low.contains("unreachable") || low.contains("network is down") || low.contains("reset") {
        NetError::Other { connection: true, msg: msg.into() }
    } else {
        NetError::Other { connection: connect, msg: msg.into() }
    }
}

fn classify(err: &ureq::Transport) -> NetError {
    use ureq::ErrorKind as K;
    let msg = err.to_string();
    let inner = std::error::Error::source(err).and_then(|s| s.downcast_ref::<std::io::Error>());
    match err.kind() {
        // the name was found, but none of its addresses answered (tcp.rs)
        K::Dns => match inner.and_then(|e| e.get_ref()).and_then(|e| e.downcast_ref::<super::tcp::ConnectFailed>()) {
            Some(failed) => match classify_io(&failed.0) {
                NetError::Other { msg, .. } => NetError::Other { connection: true, msg },
                known => known,
            },
            None => NetError::Dns(msg),
        },
        K::ConnectionFailed => classify_text(&msg, true),
        K::Io => match inner {
            Some(io) => classify_io(io),
            None => classify_text(&msg, false),
        },
        _ => classify_text(&msg, false),
    }
}

/// An HTTP failure of a simple (sign-in) request.
#[derive(Debug)]
pub enum HttpError {
    Status { status: u16, body: String },
    Net(NetError),
    Parse(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Status { status, body } => write!(f, "HTTP {status}: {}", crate::util::clip(body, 300)),
            HttpError::Net(n) => write!(f, "{}", n.describe()),
            HttpError::Parse(m) => write!(f, "{m}"),
        }
    }
}

fn is_loopback(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(|c| c == '[' || c == ']').to_lowercase()))
        .map(|h| h == "localhost" || h == "::1" || h.starts_with("127."))
        .unwrap_or(false)
}

/// A client: the system proxy from the environment, but never for an address on this machine. It follows no
/// redirect: only the configured endpoint may receive an API request, its headers and its body (auth.py
/// `api_opener`). A 3xx answer comes back as a response, which the callers turn into an error.
pub fn agent_for(url: &str, read_timeout: Duration) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(CONNECT_TIMEOUT)
        .resolver(|netloc: &str| super::tcp::resolve(netloc, CONNECT_TIMEOUT))
        .timeout_read(read_timeout)
        .timeout_write(Duration::from_secs(300))
        .user_agent(&format!("freehand/{}", super::agent::VERSION));
    if !is_loopback(url) {
        b = b.try_proxy_from_env(true);
    }
    b.build()
}

/// `Retry-After` as seconds: a number, or an HTTP date.
pub fn retry_after(value: Option<&str>) -> Option<f64> {
    let raw = value?.trim();
    let secs = match raw.parse::<f64>() {
        Ok(s) => s,
        Err(_) => {
            let when = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
            when.timestamp() as f64 - crate::util::now()
        }
    };
    if secs.is_finite() {
        Some(secs.max(0.0))
    } else {
        None
    }
}

fn header_retry(resp: &ureq::Response) -> Option<f64> {
    retry_after(resp.header("retry-after"))
}

/// POST a form, read a JSON answer ({} for an empty body). For the sign-in; not cancellable.
pub fn post_form(url: &str, fields: &[(&str, &str)], timeout: Duration) -> Result<serde_json::Value, HttpError> {
    let agent = agent_for(url, timeout);
    let resp = agent.post(url).set("Accept", "application/json").send_form(fields);
    read_json_response(resp)
}

pub fn get_json(url: &str, token: Option<&str>, timeout: Duration) -> Result<serde_json::Value, HttpError> {
    let agent = agent_for(url, timeout);
    let mut req = agent.get(url).set("Accept", "application/json");
    if let Some(t) = token {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    read_json_response(req.call())
}

/// GET a JSON document with the given headers (e.g. Anthropic's x-api-key and anthropic-version).
pub fn get_json_with(url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<serde_json::Value, HttpError> {
    let agent = agent_for(url, timeout);
    let mut req = agent.get(url).set("Accept", "application/json");
    for (k, v) in headers {
        req = req.set(k, v);
    }
    read_json_response(req.call())
}

fn read_json_response(resp: Result<ureq::Response, ureq::Error>) -> Result<serde_json::Value, HttpError> {
    match resp {
        // urllib raises HTTPError for a redirect that it does not follow
        Ok(r) if (300..400).contains(&r.status()) => {
            Err(HttpError::Status { status: r.status(), body: r.into_string().unwrap_or_default() })
        }
        Ok(r) => {
            let text = r.into_string().map_err(|e| HttpError::Net(classify_io(&e)))?;
            if text.trim().is_empty() {
                return Ok(serde_json::json!({}));
            }
            serde_json::from_str(&text).map_err(|e| HttpError::Parse(e.to_string()))
        }
        Err(ureq::Error::Status(status, r)) => {
            Err(HttpError::Status { status, body: r.into_string().unwrap_or_default() })
        }
        Err(ureq::Error::Transport(t)) => Err(HttpError::Net(classify(&t))),
    }
}

/// Why a model call's POST did not give a response to read.
#[derive(Debug)]
pub enum PostError {
    /// The service answered with an error status (HTTPStatusError).
    Status {
        status: u16,
        body: String,
        retry_after: Option<f64>,
    },
    Net(NetError),
    Cancelled,
}

/// Why reading a response that had started stopped early.
#[derive(Debug)]
pub enum ReadError {
    Net(NetError),
    /// The connection stayed alive on keep-alives, but no part of the reply came within this limit (StreamStalled).
    Stalled(Duration),
    Cancelled,
}

/// Whether a line of an SSE body belongs to the reply: the `data:` lines of everything but a ping or keepalive event.
fn is_reply_data(line: &[u8]) -> bool {
    static KEEPALIVE: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let keepalive = KEEPALIVE.get_or_init(|| {
        regex::bytes::Regex::new(r#"^data:\s*\{\s*"type"\s*:\s*"(?:ping|keepalive)""#).expect("valid regex")
    });
    line.starts_with(b"data:") && !keepalive.is_match(line)
}

enum Msg {
    Head { content_type: String, retry_after: Option<f64> },
    Line(Vec<u8>),
    End,
    Fail(PostError),
    ReadFail(NetError),
}

/// A response being read line by line, as it arrives.
pub struct Streamed {
    pub content_type: String,
    pub retry_after: Option<f64>,
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    done: bool,
    /// When the last reply data came, and how long keep-alives may go on without any.
    watch: Option<(Instant, Duration)>,
}

impl Streamed {
    /// Count the idle limit of this stream in reply data too, not only in bytes. The read timeout is reset by anything
    /// that arrives, and a service (or a proxy in front of it) that has stopped producing a reply can go on sending
    /// keep-alives for hours. Dropping the stream after the error closes its connection.
    pub fn stall_after(&mut self, limit: Duration) {
        self.watch = Some((Instant::now(), limit));
    }

    fn check_stall(&self) -> Result<(), ReadError> {
        match self.watch {
            Some((seen, limit)) if seen.elapsed() >= limit => Err(ReadError::Stalled(limit)),
            _ => Ok(()),
        }
    }

    /// The next line with its line ending, or None at the end of the body.
    pub fn next_line(&mut self) -> Result<Option<Vec<u8>>, ReadError> {
        if self.done {
            return Ok(None);
        }
        loop {
            if self.cancel.load(Ordering::SeqCst) {
                return Err(ReadError::Cancelled);
            }
            match self.rx.recv_timeout(TICK) {
                Ok(Msg::Line(l)) => {
                    match &mut self.watch {
                        Some((seen, _)) if is_reply_data(&l) => *seen = Instant::now(),
                        _ => self.check_stall()?,
                    }
                    return Ok(Some(l));
                }
                Ok(Msg::End) => {
                    self.done = true;
                    return Ok(None);
                }
                Ok(Msg::ReadFail(n)) => {
                    self.done = true;
                    return Err(ReadError::Net(n));
                }
                Ok(_) => continue,
                Err(RecvTimeoutError::Timeout) => self.check_stall()?,
                Err(RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Err(ReadError::Net(NetError::Other { connection: true, msg: "reader stopped".into() }));
                }
            }
        }
    }

    /// The whole remaining body.
    pub fn read_all(&mut self) -> Result<Vec<u8>, ReadError> {
        let mut out = vec![];
        while let Some(l) = self.next_line()? {
            out.extend_from_slice(&l);
        }
        Ok(out)
    }
}

/// POST `body` and start reading the answer. `idle` is how long the service may stay silent (the
/// stream_idle_timeout_ms setting); `cancel` stops the wait.
pub fn post_streamed(
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    idle: Duration,
    cancel: Arc<AtomicBool>,
) -> Result<Streamed, PostError> {
    let (tx, rx) = mpsc::channel::<Msg>();
    let url_owned = url.to_string();
    let headers = headers.to_vec();
    std::thread::Builder::new()
        .name("freehand-http".into())
        .spawn(move || {
            let agent = agent_for(&url_owned, idle);
            let mut req = agent.post(&url_owned);
            for (k, v) in &headers {
                req = req.set(k, v);
            }
            match req.send_bytes(&body) {
                Ok(resp) if (300..400).contains(&resp.status()) => {
                    let status = resp.status();
                    let fail = PostError::Status { status, body: REDIRECT_ERROR.into(), retry_after: None };
                    let _ = tx.send(Msg::Fail(fail));
                }
                Ok(resp) => {
                    let content_type = resp.header("content-type").unwrap_or("").to_string();
                    let ra = header_retry(&resp);
                    if tx.send(Msg::Head { content_type, retry_after: ra }).is_err() {
                        return;
                    }
                    let mut reader = BufReader::new(resp.into_reader());
                    loop {
                        let mut line = Vec::new();
                        match reader.read_until(b'\n', &mut line) {
                            Ok(0) => {
                                let _ = tx.send(Msg::End);
                                return;
                            }
                            Ok(_) => {
                                if tx.send(Msg::Line(line)).is_err() {
                                    return;
                                }
                            }
                            Err(e) => {
                                let _ = tx.send(Msg::ReadFail(classify_io(&e)));
                                return;
                            }
                        }
                    }
                }
                Err(ureq::Error::Status(status, resp)) => {
                    let ra = header_retry(&resp);
                    let mut text = String::new();
                    let _ = resp.into_reader().take(4_000_000).read_to_string(&mut text);
                    let _ = tx.send(Msg::Fail(PostError::Status { status, body: text, retry_after: ra }));
                }
                Err(ureq::Error::Transport(t)) => {
                    let _ = tx.send(Msg::Fail(PostError::Net(classify(&t))));
                }
            }
        })
        .map_err(|e| PostError::Net(NetError::Other { connection: false, msg: e.to_string() }))?;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(PostError::Cancelled);
        }
        match rx.recv_timeout(TICK) {
            Ok(Msg::Head { content_type, retry_after }) => {
                return Ok(Streamed { content_type, retry_after, rx, cancel, done: false, watch: None });
            }
            Ok(Msg::Fail(e)) => return Err(e),
            Ok(_) => continue,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(PostError::Net(NetError::Other { connection: false, msg: "request thread stopped".into() }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_numbers_and_dates() {
        assert_eq!(retry_after(Some("3")), Some(3.0));
        assert_eq!(retry_after(Some("-2")), Some(0.0));
        assert_eq!(retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")), Some(0.0));
        assert_eq!(retry_after(Some("soon")), None);
        assert_eq!(retry_after(None), None);
    }

    #[test]
    fn only_reply_data_resets_the_stall_watch() {
        for line in ["data: {\"type\": \"response.created\"}\n", "data: [DONE]\n", "data: {\"type\": \"pinged\"}\n"] {
            assert!(is_reply_data(line.as_bytes()), "{line}");
        }
        let keepalives = [
            ": keep-alive\n",
            "\n",
            "event: message\n",
            "retry: 5\n",
            "data: {\"type\": \"ping\"}\n",
            "data:{ \"type\" : \"keepalive\", \"sequence_number\": 1}\n",
        ];
        for line in keepalives {
            assert!(!is_reply_data(line.as_bytes()), "{line}");
        }
    }

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("http://127.0.0.1:4000/v1"));
        assert!(is_loopback("http://localhost/v1"));
        assert!(is_loopback("http://[::1]:8080"));
        assert!(!is_loopback("https://api.openai.com/v1"));
    }

    /// A server that answers `/direct` with `{"ok": true}` and `/<status>` with that redirect to `/direct`.
    fn redirecting_server() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let paths = Arc::new(std::sync::Mutex::new(vec![]));
        let seen = paths.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                if reader.read_line(&mut head).unwrap_or(0) == 0 {
                    continue; // a connection that only tried the address
                }
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                seen.lock().unwrap().push(path.clone());
                let reply = if path == "/direct" {
                    let body = r#"{"ok": true}"#;
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else {
                    format!(
                        "HTTP/1.1 {} Moved\r\nLocation: /direct\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        &path[1..]
                    )
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (url, paths)
    }

    #[test]
    fn api_requests_require_the_final_url() {
        let (url, paths) = redirecting_server();
        let t = Duration::from_secs(5);
        let model = |path: &str| {
            let cancel = Arc::new(AtomicBool::new(false));
            post_streamed(&format!("{url}{path}"), &[], b"{}".to_vec(), t, cancel).map(|mut s| s.read_all().unwrap())
        };
        assert_eq!(get_json(&format!("{url}/direct"), None, t).unwrap(), serde_json::json!({"ok": true}));
        assert_eq!(post_form(&format!("{url}/direct"), &[], t).unwrap(), serde_json::json!({"ok": true}));
        assert_eq!(model("/direct").unwrap(), b"{\"ok\": true}");
        for status in [301u16, 302, 303, 307, 308] {
            let path = format!("/{status}");
            paths.lock().unwrap().clear();
            for res in [get_json(&format!("{url}{path}"), None, t), post_form(&format!("{url}{path}"), &[], t)] {
                match res {
                    Err(HttpError::Status { status: s, .. }) => assert_eq!(s, status),
                    other => panic!("{status}: {other:?}"),
                }
            }
            match model(&path) {
                Err(PostError::Status { status: s, body, retry_after: None }) => {
                    assert_eq!(s, status);
                    assert_eq!(body, REDIRECT_ERROR);
                }
                other => panic!("{status}: {other:?}"),
            }
            assert_eq!(*paths.lock().unwrap(), vec![path.clone(), path.clone(), path]);
        }
    }

    #[test]
    fn refused_connection_is_classified() {
        // a port nothing listens on: bind, take the port, close
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // localhost usually has two addresses, which are tried before ureq connects
        for host in ["127.0.0.1", "localhost"] {
            let cancel = Arc::new(AtomicBool::new(false));
            let err = post_streamed(&format!("http://{host}:{port}/x"), &[], vec![], Duration::from_secs(5), cancel)
                .err()
                .unwrap();
            match err {
                PostError::Net(n) => assert!(matches!(n, NetError::Refused(_)), "{host}: {n:?}"),
                other => panic!("{host}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_name_with_two_addresses_reaches_the_one_that_listens() {
        let (url, _) = redirecting_server();
        let url = url.replace("127.0.0.1", "localhost");
        let got = get_json(&format!("{url}/direct"), None, Duration::from_secs(5)).unwrap();
        assert_eq!(got, serde_json::json!({"ok": true}));
    }
}
