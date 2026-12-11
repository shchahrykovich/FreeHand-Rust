//! A fake model server on 127.0.0.1 for the offline tests: it records each request and answers with scripted
//! replies (server-sent event streams or error statuses). No real API is called.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const KEY_ENV: &str = "FH_TEST_KEY";
pub const KEY: &str = "test-key-not-a-secret";

/// One FREEHAND_HOME for the whole test binary (the variable is process-wide), and the fake key.
pub fn setup() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        std::env::set_var("FREEHAND_HOME", &dir);
        std::env::set_var(KEY_ENV, KEY);
        dir
    })
}

#[derive(Debug, Clone)]
pub struct Req {
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Req {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub enum Reply {
    Sse(String),
    Status(u16, String),
    /// A stream of `head` and then only `beat`, every 20 ms, until the client hangs up (or for 12 s).
    Stall {
        head: String,
        beat: &'static str,
    },
    /// A stream whose parts come 150 ms apart, with `beat` in between.
    Slow {
        parts: Vec<String>,
        beat: &'static str,
    },
}

const STREAM_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

pub struct Fake {
    pub base: String,
    pub requests: Arc<Mutex<Vec<Req>>>,
    /// How many stalled streams the client gave up.
    pub hung_up: Arc<AtomicUsize>,
}

fn stall(stream: &mut TcpStream, head: &str, beat: &str) -> bool {
    let end = Instant::now() + Duration::from_secs(12);
    let mut sent = stream.write_all(format!("{STREAM_HEAD}{head}").as_bytes());
    while sent.is_ok() && Instant::now() < end {
        sent = stream.write_all(beat.as_bytes());
        std::thread::sleep(Duration::from_millis(20));
    }
    sent.is_err()
}

fn slow(stream: &mut TcpStream, parts: &[String], beat: &str) {
    let _ = stream.write_all(STREAM_HEAD.as_bytes());
    for part in parts {
        let _ = stream.write_all(part.as_bytes());
        for _ in 0..2 {
            let _ = stream.write_all(beat.as_bytes());
            std::thread::sleep(Duration::from_millis(75));
        }
    }
}

/// Serve the scripted replies, one per request, in order.
pub fn serve(replies: Vec<Reply>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(vec![]));
    let seen = requests.clone();
    let hung_up = Arc::new(AtomicUsize::new(0));
    let gave_up = hung_up.clone();
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut headers = vec![];
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            let len: usize = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.parse().unwrap())
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.lock().unwrap().push(Req { path, headers, body });
            let out = match replies.next() {
                Some(Reply::Stall { head, beat }) => {
                    if stall(&mut stream, &head, beat) {
                        gave_up.fetch_add(1, Ordering::SeqCst);
                    }
                    continue;
                }
                Some(Reply::Slow { parts, beat }) => {
                    slow(&mut stream, &parts, beat);
                    continue;
                }
                Some(Reply::Sse(text)) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: \
                    close\r\n\r\n{text}"
                ),
                Some(Reply::Status(code, text)) => format!(
                    "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: \
                        close\r\n\r\n{text}",
                    text.len()
                ),
                None => "HTTP/1.1 500 Error\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_string(),
            };
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    Fake { base, requests, hung_up }
}

pub fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

pub fn usage() -> Value {
    json!({"input_tokens": 1000, "input_tokens_details": {"cached_tokens": 200}, "output_tokens": 50,
           "output_tokens_details": {"reasoning_tokens": 10}})
}

pub fn responses_call(call_id: &str, command: &str) -> Reply {
    let args = json!({"command": command, "description": "Run a test command"}).to_string();
    Reply::Sse(sse(&[
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "function_call", "id": "fc_1", "call_id": call_id, "name": "bash", "arguments": args}}),
        json!({"type": "response.completed", "response": {"status": "completed", "model": "gpt-6.1-sol",
            "usage": usage()}}),
    ]))
}

pub fn responses_text(text: &str) -> Reply {
    Reply::Sse(sse(&[
        json!({"type": "response.output_text.delta", "delta": text}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text",
                   "text": text}]}}),
        json!({"type": "response.completed", "response": {"status": "completed", "model": "gpt-6.1-sol",
            "usage": usage()}}),
    ]))
}
