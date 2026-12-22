//! Which of a name's addresses to connect to (tcp.py `connect_tcp`): staggered attempts under one deadline, so an
//! address that does not answer cannot use up the time of the ones after it.
//!
//! ureq takes no connected socket, only the addresses to try. So the attempts run in its resolver, which then gives
//! it the one address that answered. A name with one address is not tried first.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const STAGGER: Duration = Duration::from_millis(250);

/// No address answered. ureq reports every error of a resolver as a failed name lookup; this type tells them apart.
#[derive(Debug)]
pub struct ConnectFailed(pub io::Error);

impl fmt::Display for ConnectFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ConnectFailed {}

/// Keep the resolver's first choice, but don't make a working family wait behind every address of a stalled one.
fn interleave(addresses: Vec<SocketAddr>) -> VecDeque<SocketAddr> {
    let Some(first) = addresses.first().map(SocketAddr::is_ipv6) else { return VecDeque::new() };
    let (preferred, alternate): (Vec<_>, Vec<_>) = addresses.into_iter().partition(|a| a.is_ipv6() == first);
    let (mut preferred, mut alternate) = (preferred.into_iter(), alternate.into_iter());
    let mut ordered = VecDeque::new();
    loop {
        match (preferred.next(), alternate.next()) {
            (None, None) => return ordered,
            (a, b) => ordered.extend(a.into_iter().chain(b)),
        }
    }
}

/// The first address that *connect* reaches within *timeout*. An attempt gets a head start of 250 ms, or less when
/// the deadline is short; one that fails makes room for the next at once.
fn first_to_answer<C>(addresses: Vec<SocketAddr>, timeout: Duration, connect: C) -> io::Result<SocketAddr>
where
    C: Fn(SocketAddr, Duration) -> io::Result<()> + Send + Sync + 'static,
{
    let connect = Arc::new(connect);
    let mut targets = interleave(addresses);
    let deadline = Instant::now() + timeout;
    let mut next_try = Instant::now();
    let mut pending = 0;
    let mut error = io::Error::new(io::ErrorKind::NotFound, "the name has no addresses");
    let (tx, rx) = mpsc::channel();
    while pending > 0 || !targets.is_empty() {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        if pending == 0 || now >= next_try {
            if let Some(addr) = targets.pop_front() {
                let left = deadline - now;
                let (connect, tx) = (connect.clone(), tx.clone());
                // An attempt that lost closes its socket when it ends, at the deadline at the latest.
                let started = std::thread::Builder::new().name("freehand-connect".into()).spawn(move || {
                    let _ = tx.send((addr, connect(addr, left)));
                });
                match started {
                    Ok(_) => pending += 1,
                    Err(e) => error = e,
                }
                // Leave each remaining address a chance, even with a short deadline.
                next_try = now + STAGGER.min(left / (targets.len() as u32 + 1));
                continue;
            }
        }
        let until = if targets.is_empty() { deadline } else { deadline.min(next_try) };
        match rx.recv_timeout(until - now) {
            Ok((addr, Ok(()))) => return Ok(addr),
            Ok((_, Err(e))) => {
                error = e;
                pending -= 1;
                next_try = now;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => unreachable!("this function holds a sender"),
        }
    }
    Err(error)
}

/// The address to connect to for *netloc* ("host:port").
pub fn resolve(netloc: &str, timeout: Duration) -> io::Result<Vec<SocketAddr>> {
    let addresses: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
    if addresses.len() < 2 {
        return Ok(addresses);
    }
    first_to_answer(addresses, timeout, |addr, left| TcpStream::connect_timeout(&addr, left).map(drop))
        .map(|addr| vec![addr])
        .map_err(|e| io::Error::new(e.kind(), ConnectFailed(e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn v4(n: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 8000 + n))
    }

    fn v6(n: u16) -> SocketAddr {
        SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 8000 + n))
    }

    /// An address that never answers.
    fn stall(left: Duration) -> io::Result<()> {
        std::thread::sleep(left);
        Err(io::ErrorKind::TimedOut.into())
    }

    #[test]
    fn the_other_family_gets_the_second_attempt_and_peers_keep_their_order() {
        assert_eq!(interleave(vec![v6(0), v6(1), v6(2), v4(3), v4(4)]), [v6(0), v4(3), v6(1), v4(4), v6(2)]);
        assert_eq!(interleave(vec![v4(0), v6(1), v6(2)]), [v4(0), v6(1), v6(2)]);
        assert!(interleave(vec![]).is_empty());
    }

    #[test]
    fn a_stalled_address_gives_way_to_the_next_after_its_head_start() {
        let start = Instant::now();
        let tried = Arc::new(Mutex::new(vec![]));
        let seen = tried.clone();
        let won = first_to_answer(vec![v6(0), v6(1), v4(2)], Duration::from_secs(5), move |a, left| {
            seen.lock().unwrap().push(a);
            if a == v4(2) {
                Ok(())
            } else {
                stall(left)
            }
        });
        assert_eq!(won.unwrap(), v4(2));
        let took = start.elapsed();
        assert!(took >= STAGGER && took < Duration::from_secs(2), "{took:?}");
        assert_eq!(*tried.lock().unwrap(), [v6(0), v4(2)]);
    }

    #[test]
    fn stalled_addresses_share_one_deadline_and_all_get_a_try() {
        let start = Instant::now();
        let tried = Arc::new(Mutex::new(0));
        let seen = tried.clone();
        let e = first_to_answer(vec![v4(0), v4(1), v4(2)], Duration::from_millis(300), move |_, left| {
            *seen.lock().unwrap() += 1;
            stall(left * 3)
        })
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert_eq!(*tried.lock().unwrap(), 3);
        assert!(start.elapsed() < Duration::from_millis(800), "{:?}", start.elapsed());
    }

    #[test]
    fn a_refused_address_makes_room_for_the_next_at_once() {
        let start = Instant::now();
        let refuse = |a| if a == v4(1) { Ok(()) } else { Err(io::ErrorKind::ConnectionRefused.into()) };
        assert_eq!(first_to_answer(vec![v6(0), v4(1)], Duration::from_secs(5), move |a, _| refuse(a)).unwrap(), v4(1));
        assert!(start.elapsed() < STAGGER, "{:?}", start.elapsed());
        let all = first_to_answer(vec![v6(0), v4(2)], Duration::from_secs(5), move |a, _| refuse(a));
        assert_eq!(all.unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
    }
}
