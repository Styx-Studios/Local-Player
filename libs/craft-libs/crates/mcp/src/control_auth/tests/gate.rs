//! The server's handshake over real loopback sockets.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::{AuthLimits, BUSY, Gate, HandshakeError, MAX_AUTH_LINE, REFUSED, Token, auth_line};
use super::test_token;

const PATIENCE: Duration = Duration::from_secs(5);

/// How a connection's handshake ended, as the server saw it.
fn outcome<T>(r: &Result<T, HandshakeError>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(HandshakeError::Refused) => "refused",
        Err(HandshakeError::TooLong) => "too long",
        Err(HandshakeError::TimedOut) => "timed out",
        Err(HandshakeError::Closed) => "closed",
        Err(HandshakeError::Evicted) => "evicted",
        Err(HandshakeError::Busy) => "busy",
        Err(HandshakeError::Io(_)) => "io",
    }
}

/// A stand-in app: the gate in front, then every request answered with its method.
pub(super) fn serve(token: Token, limits: AuthLimits) -> (SocketAddr, Gate, Receiver<&'static str>) {
    serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), token, limits)
}

/// [`serve`] on a listener the test already bound.
pub(super) fn serve_on(listener: TcpListener, token: Token, limits: AuthLimits) -> (SocketAddr, Gate, Receiver<&'static str>) {
    let addr = listener.local_addr().unwrap();
    let gate = Gate::with_limits(token, limits);
    let (tx, rx) = channel();
    let accepting = gate.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let admitted = accepting.admit(stream.unwrap());
            let tx = tx.clone();
            std::thread::spawn(move || {
                let result = admitted.handshake();
                let _ = tx.send(outcome(&result));
                let Ok(conn) = result else { return };
                conn.serve(|mut reader, mut writer| {
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                        let req: Value = serde_json::from_str(line.trim()).unwrap();
                        writeln!(writer, "{}", json!({"id": req["id"], "ok": true, "result": req["method"]})).unwrap();
                        line.clear();
                    }
                });
            });
        }
    });
    (addr, gate, rx)
}

fn connect(addr: SocketAddr) -> (BufReader<TcpStream>, TcpStream) {
    let s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(PATIENCE)).unwrap();
    (BufReader::new(s.try_clone().unwrap()), s)
}

fn reply(reader: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(line.trim()).unwrap()
}

/// The server closed: nothing more to read (a reset counts as closed too).
fn closed(reader: &mut BufReader<TcpStream>) -> bool {
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).map_or(true, |_| rest.is_empty())
}

fn refused_by(addr: SocketAddr, first: &[u8]) -> Value {
    let (mut reader, mut writer) = connect(addr);
    writer.write_all(first).unwrap();
    let answer = reply(&mut reader);
    assert!(closed(&mut reader));
    answer
}

#[test]
fn the_right_token_opens_the_channel_even_with_a_request_in_the_same_write() {
    let token = test_token();
    let (addr, _gate, outcomes) = serve(token.clone(), AuthLimits::default());
    let (mut reader, mut writer) = connect(addr);
    let both = format!("{}\n{}\n", auth_line(3, &token), json!({"id": 4, "method": "doc.inspect"}));
    writer.write_all(both.as_bytes()).unwrap();
    assert_eq!(reply(&mut reader), json!({"id": 3, "ok": true, "result": {"authenticated": true}}));
    assert_eq!(reply(&mut reader), json!({"id": 4, "ok": true, "result": "doc.inspect"}));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "ok");
}

#[test]
fn a_wrong_token_is_refused_and_closed() {
    let (addr, gate, outcomes) = serve(test_token(), AuthLimits::default());
    let answer = refused_by(addr, format!("{}\n", auth_line(1, &test_token())).as_bytes());
    assert_eq!(answer, json!({"ok": false, "error": REFUSED}));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "refused");
    assert_eq!(gate.pending(), 0, "the place is given back");
}

#[test]
fn a_missing_token_is_refused_and_closed() {
    let (addr, _gate, outcomes) = serve(test_token(), AuthLimits::default());
    let answer = refused_by(addr, b"{\"id\":1,\"method\":\"auth\",\"params\":{}}\n");
    assert_eq!(answer, json!({"ok": false, "error": REFUSED}));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "refused");
}

#[test]
fn a_first_line_that_is_not_json_is_refused_and_closed() {
    let (addr, _gate, outcomes) = serve(test_token(), AuthLimits::default());
    let answer = refused_by(addr, b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(answer, json!({"ok": false, "error": REFUSED}));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "refused");
}

#[test]
fn a_first_line_too_long_is_refused_without_waiting_for_the_timeout() {
    let limits = AuthLimits { timeout: Duration::from_secs(60), ..AuthLimits::default() };
    let (addr, gate, outcomes) = serve(test_token(), limits);
    let started = Instant::now();
    let answer = refused_by(addr, &vec![b'a'; MAX_AUTH_LINE + 10]);
    assert_eq!(answer, json!({"ok": false, "error": REFUSED}));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "too long");
    assert_eq!(gate.pending(), 0, "the place is given back");
    assert!(started.elapsed() < PATIENCE);
}

#[test]
fn a_silent_peer_is_refused_at_the_deadline() {
    let limits = AuthLimits { timeout: Duration::from_millis(200), ..AuthLimits::default() };
    let (addr, gate, outcomes) = serve(test_token(), limits);
    let (mut reader, _writer) = connect(addr);
    assert_eq!(reply(&mut reader), json!({"ok": false, "error": REFUSED}));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "timed out");
    assert!(closed(&mut reader));
    assert_eq!(gate.pending(), 0, "the place is given back");
}

/// Wait until the gate holds `n` waiting connections.
fn until_pending(gate: &Gate, n: usize) {
    let deadline = Instant::now() + PATIENCE;
    while gate.pending() != n {
        assert!(Instant::now() < deadline, "pending stayed {}", gate.pending());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The pool is full: the peer that has waited longest gives way to the new one, and is told why.
#[test]
fn with_every_waiting_place_taken_the_oldest_peer_is_told_busy() {
    let limits = AuthLimits { max_pending: 1, ..AuthLimits::default() };
    let (addr, gate, outcomes) = serve(test_token(), limits);
    let (mut silent, _silent_writer) = connect(addr);
    until_pending(&gate, 1);
    let _newer = connect(addr);
    assert_eq!(reply(&mut silent), json!({"ok": false, "error": BUSY}));
    assert!(closed(&mut silent));
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "evicted");
    until_pending(&gate, 1);
}

#[test]
fn an_authenticated_connection_holds_no_waiting_place() {
    let token = test_token();
    let limits = AuthLimits { max_pending: 1, ..AuthLimits::default() };
    let (addr, gate, outcomes) = serve(token.clone(), limits);
    let mut open = Vec::new();
    for id in 0..3 {
        let (mut reader, mut writer) = connect(addr);
        writeln!(writer, "{}", auth_line(id, &token)).unwrap();
        assert_eq!(reply(&mut reader)["ok"], json!(true));
        assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "ok");
        until_pending(&gate, 0);
        open.push((reader, writer));
    }
}
