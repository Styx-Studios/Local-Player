//! The gate's limits: the total deadline, the waiting places, the drain, the timeouts handed on.

use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use serde_json::json;

use super::super::{AuthLimits, ControlStream, Gate, MAX_AUTH_TIMEOUT, MAX_REFUSED_GRACE, REFUSED, auth_line};
use super::gate::serve;
use super::test_token;

const PATIENCE: Duration = Duration::from_secs(5);

#[test]
fn a_peer_sending_one_byte_at_a_time_is_cut_at_the_total_deadline() {
    let token = test_token();
    let limits = AuthLimits { timeout: Duration::from_millis(600), ..AuthLimits::default() };
    let (addr, gate, outcomes) = serve(token.clone(), limits);
    let stream = TcpStream::connect(addr).unwrap();
    stream.set_nodelay(true).unwrap();
    let started = Instant::now();
    let line = format!("{}\n", auth_line(1, &token));
    let mut slow = stream.try_clone().unwrap();
    std::thread::spawn(move || {
        for b in line.bytes() {
            if slow.write_all(&[b]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    assert_eq!(outcomes.recv_timeout(Duration::from_secs(20)).unwrap(), "timed out");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(gate.pending(), 0);
}

#[test]
fn a_peer_that_closes_mid_line_gives_its_place_back() {
    let (addr, gate, outcomes) = serve(test_token(), AuthLimits::default());
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(b"{\"id\":1,\"method\"").unwrap();
    s.shutdown(Shutdown::Write).unwrap();
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "closed");
    assert_eq!(gate.pending(), 0);
}

#[test]
fn an_admitted_connection_dropped_without_a_handshake_gives_its_place_back() {
    let gate = Gate::with_limits(test_token(), AuthLimits { max_pending: 1, ..AuthLimits::default() });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let admitted = gate.admit(listener.accept().unwrap().0);
    assert_eq!(gate.pending(), 1);
    drop(admitted);
    assert_eq!(gate.pending(), 0);
}

#[test]
fn a_request_sent_with_a_wrong_token_still_lets_the_peer_read_the_refusal() {
    let (addr, _gate, outcomes) = serve(test_token(), AuthLimits::default());
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(PATIENCE)).unwrap();
    // Enough after the token that a close without draining resets the connection.
    let both = format!("{}\n{}\n", auth_line(1, &test_token()), json!({"id": 2, "method": "file.save", "params": {"pad": "x".repeat(32 << 10)}}));
    s.write_all(both.as_bytes()).unwrap();
    // Read only once the server has closed: a close that skipped the drain has reset the
    // connection by then, and the refusal waiting here is discarded with it (seen on Windows; on
    // Linux a reset may leave received bytes readable, so there the test can't tell the two).
    std::thread::sleep(Duration::from_millis(400));
    let mut all = Vec::new();
    let read = s.read_to_end(&mut all);
    let text = String::from_utf8_lossy(&all);
    assert!(text.contains(REFUSED), "read {read:?}: {text:?}");
    assert_eq!(text.lines().count(), 1, "the pipelined request is never answered");
    assert_eq!(outcomes.recv_timeout(PATIENCE).unwrap(), "refused");
}

/// One handshake on a real loopback pair, with `limits`; the authenticated parts.
fn handshake_with(limits: AuthLimits) -> (BufReader<ControlStream>, ControlStream) {
    let token = test_token();
    let gate = Gate::with_limits(token.clone(), limits);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    writeln!(peer, "{}", auth_line(1, &token)).unwrap();
    let admitted = gate.admit(listener.accept().unwrap().0);
    let (reader, writer, _place) = admitted.handshake().unwrap().into_parts();
    (reader, writer)
}

#[test]
fn the_authenticated_connection_gets_the_idle_and_write_timeouts() {
    let limits = AuthLimits { idle_timeout: Some(Duration::from_secs(77)), write_timeout: Some(Duration::from_secs(33)), ..AuthLimits::default() };
    let (reader, writer) = handshake_with(limits);
    assert_eq!(reader.get_ref().read_timeout().unwrap(), Some(Duration::from_secs(77)));
    assert_eq!(writer.write_timeout().unwrap(), Some(Duration::from_secs(33)));
}

#[test]
fn a_zero_idle_or_write_timeout_means_none_and_the_right_token_still_gets_in() {
    let limits = AuthLimits { idle_timeout: Some(Duration::ZERO), write_timeout: Some(Duration::ZERO), ..AuthLimits::default() };
    let (reader, writer) = handshake_with(limits);
    assert_eq!(reader.get_ref().read_timeout().unwrap(), None);
    assert_eq!(writer.write_timeout().unwrap(), None);
}

#[test]
fn a_zero_deadline_or_pool_is_raised_to_the_minimum() {
    let limits = AuthLimits { timeout: Duration::ZERO, max_pending: 0, ..AuthLimits::default() };
    let gate = Gate::with_limits(test_token(), limits);
    assert_eq!((gate.limits().timeout, gate.limits().max_pending), (Duration::from_millis(1), 1));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let _admitted = gate.admit(listener.accept().unwrap().0);
    assert_eq!(gate.pending(), 1, "one place, not none");
}

#[test]
fn the_defaults_are_those_of_the_apps() {
    let d = AuthLimits::default();
    assert_eq!((d.timeout, d.max_pending, d.refused_grace), (Duration::from_secs(10), 16, Duration::from_millis(250)));
    assert_eq!((d.idle_timeout, d.write_timeout), (Some(Duration::from_secs(600)), Some(Duration::from_secs(30))));
}

#[test]
fn a_huge_deadline_or_grace_is_lowered_to_the_maximum_and_the_right_token_still_gets_in() {
    let limits = AuthLimits { timeout: Duration::MAX, refused_grace: Duration::MAX, ..AuthLimits::default() };
    let gate = Gate::with_limits(test_token(), limits);
    assert_eq!((gate.limits().timeout, gate.limits().refused_grace), (MAX_AUTH_TIMEOUT, MAX_REFUSED_GRACE));
    let (reader, _writer) = handshake_with(limits);
    assert_eq!(reader.get_ref().read_timeout().unwrap(), Some(Duration::from_secs(600)));
}
