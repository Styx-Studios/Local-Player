//! The server's accept loop: the authenticated places, the refusals a client can still read, and
//! silent connections that must not keep the token's owner out.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::{
    AuthLimits, BUSY, BUSY_CONNECTIONS, ConnectError, ControlStream, Gate, GateEvent, HandshakeOutcome, Token, TokenSource, auth_line,
};
use super::test_token;
use crate::remote::Remote;

const PATIENCE: Duration = Duration::from_secs(5);

/// The app's side: `gate.accept_loop` on a free port, every request answered with its method; a
/// request `"refuse"` is refused by the app (`refuse_and_close`).
pub(super) fn app(token: Token, limits: AuthLimits) -> (SocketAddr, Gate) {
    let gate = Gate::with_limits(token, limits);
    (serve_gate(&gate), gate)
}

/// [`app`] with the gate given (one with an event callback).
fn serve_gate(gate: &Gate) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let looping = gate.clone();
    let refusing = gate.clone();
    std::thread::spawn(move || {
        looping.accept_loop(listener, move |mut reader: BufReader<ControlStream>, mut writer: ControlStream| {
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                if req["method"] == "refuse" {
                    refusing.refuse_and_close(&mut reader, &mut writer, "request line too long");
                    return;
                }
                if writeln!(writer, "{}", json!({"id": req["id"], "ok": true, "result": req["method"]})).is_err() {
                    return;
                }
                line.clear();
            }
        });
    });
    at
}

/// A gate whose events arrive on the receiver.
fn watched(token: Token, limits: AuthLimits) -> (Gate, Receiver<GateEvent>) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let gate = Gate::with_limits(token, limits).on_event(move |event| {
        let _ = tx.lock().unwrap().send(event);
    });
    (gate, rx)
}

/// Wait for the first event that `wanted` picks, skipping the others.
fn wait_for(events: &Receiver<GateEvent>, what: &str, wanted: impl Fn(&GateEvent) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(left) {
            Ok(event) if wanted(&event) => return,
            Ok(_) => {}
            Err(_) => panic!("never: {what}"),
        }
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Everything the server sends on a connection that wrote `first`, read once the server is done
/// with it (a close that resets the connection loses what was waiting to be read).
fn all_after(at: SocketAddr, first: &str) -> Result<String, std::io::Error> {
    let mut s = TcpStream::connect(at)?;
    s.set_read_timeout(Some(PATIENCE))?;
    s.write_all(first.as_bytes())?;
    std::thread::sleep(Duration::from_millis(400));
    let mut all = Vec::new();
    s.read_to_end(&mut all)?;
    Ok(String::from_utf8_lossy(&all).into_owned())
}

/// A request big enough that a close leaving it unread resets the connection.
fn padded(id: u64) -> String {
    json!({"id": id, "method": "file.save", "params": {"pad": "x".repeat(32 << 10)}}).to_string()
}

#[test]
fn past_the_authenticated_places_a_client_is_told_busy_instead_of_authenticated() {
    let token = test_token();
    let (at, gate) = app(token.clone(), AuthLimits { max_authenticated: 1, ..AuthLimits::default() });
    let mut first = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())).unwrap();
    assert_eq!(first.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    until("one authenticated connection", || gate.authenticated() == 1);
    for round in 0..6 {
        let text = all_after(at, &format!("{}\n{}\n", auth_line(1, &token), padded(2))).unwrap_or_else(|e| panic!("round {round}: {e}"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines, [json!({"ok": false, "error": BUSY_CONNECTIONS}).to_string()], "round {round}");

        let mut second = Remote::lazy_authenticated(&at.to_string(), TokenSource::Fixed(token.clone()));
        let e = second.call("doc.save", json!({})).unwrap_err();
        assert!(e.contains("busy") && e.contains("nothing was sent") && !e.contains("may have completed"), "round {round}: {e}");
        let busy = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())).unwrap_err();
        assert!(matches!(busy, ConnectError::Busy(_)), "round {round}: {busy:?}");
    }
    assert_eq!(gate.authenticated(), 1);
}

#[test]
fn the_place_is_given_back_when_the_app_is_done_with_the_connection() {
    let token = test_token();
    let (at, gate) = app(token.clone(), AuthLimits { max_authenticated: 1, ..AuthLimits::default() });
    let mut first = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())).unwrap();
    first.call("doc.inspect", json!({})).unwrap();
    drop(first);
    until("the place given back", || gate.authenticated() == 0);
    let mut second = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).unwrap();
    assert_eq!(second.call("doc.save", json!({})).unwrap(), json!("doc.save"));
}

#[test]
fn an_app_refusal_after_the_token_is_still_read_by_the_client() {
    let token = test_token();
    let (at, _gate) = app(token.clone(), AuthLimits::default());
    let refuse = json!({"id": 2, "method": "refuse"});
    for round in 0..6 {
        let text = all_after(at, &format!("{}\n{refuse}\n{}\n", auth_line(1, &token), padded(3))).unwrap_or_else(|e| panic!("round {round}: {e}"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "round {round}: {text:?}");
        assert!(lines[0].contains("\"authenticated\":true"), "round {round}: {text:?}");
        assert_eq!(lines[1], json!({"ok": false, "error": "request line too long"}).to_string(), "round {round}");
    }
}

/// The pilot's reset: the server turns a connection away and closes it before the client's token
/// arrives; the token then reaches a closed socket, which resets the connection and, on Windows,
/// throws away the answer the client had not read yet. Here the first connection is let go, the
/// server has written why, and only then does the client send its token and, once the server is
/// done with the connection, read: it still reads `busy`.
#[test]
fn a_client_turned_away_before_its_token_arrives_still_reads_why() {
    let token = test_token();
    let limits = AuthLimits { max_pending: 1, refused_grace: Duration::from_millis(300), ..AuthLimits::default() };
    let (gate, events) = watched(token.clone(), limits);
    let at = serve_gate(&gate);
    let mut first = TcpStream::connect(at).unwrap();
    first.set_read_timeout(Some(PATIENCE)).unwrap();
    until("one waiting", || gate.pending() == 1);
    let mut second = TcpStream::connect(at).unwrap();
    second.set_read_timeout(Some(PATIENCE)).unwrap();
    wait_for(&events, "the first let go", |e| matches!(e, GateEvent::LetGo));
    // The server has written its answer (without reading it here) ...
    first.peek(&mut [0u8]).unwrap();
    // ... and now the token comes, then the client waits until the server is done with it.
    writeln!(first, "{}", auth_line(1, &token)).unwrap();
    wait_for(&events, "the first answered and closed", |e| matches!(e, GateEvent::Handshake(HandshakeOutcome::Evicted)));
    let mut line = String::new();
    let read = BufReader::new(&first).read_line(&mut line);
    assert!(matches!(read, Ok(n) if n > 0), "the client lost the answer: {read:?}");
    assert_eq!(line.trim_end(), json!({"ok": false, "error": BUSY}).to_string());

    writeln!(second, "{}", auth_line(2, &token)).unwrap();
    let mut line = String::new();
    BufReader::new(&second).read_line(&mut line).unwrap();
    assert!(line.contains("\"authenticated\":true"), "{line}");
}

/// The review's probe: sixteen connections that never send a byte, then the token's owner.
#[test]
fn sixteen_silent_connections_do_not_keep_the_owner_out() {
    let token = test_token();
    let (at, gate) = app(token.clone(), AuthLimits::default());
    let silent: Vec<TcpStream> = (0..16).map(|_| TcpStream::connect(at).unwrap()).collect();
    until("sixteen waiting", || gate.pending() == 16);
    let started = Instant::now();
    let mut owner = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).expect("the owner gets in");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(owner.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    drop(silent);
}

#[test]
fn the_oldest_silent_connection_is_the_one_let_go() {
    let token = test_token();
    let (at, gate) = app(token.clone(), AuthLimits { max_pending: 2, ..AuthLimits::default() });
    let oldest = TcpStream::connect(at).unwrap();
    until("one waiting", || gate.pending() == 1);
    let newer = TcpStream::connect(at).unwrap();
    until("two waiting", || gate.pending() == 2);

    Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).expect("the owner gets in");

    oldest.set_read_timeout(Some(PATIENCE)).unwrap();
    let started = Instant::now();
    let mut told = String::new();
    // The oldest is told and closed (or, where the close resets it, closed): quickly either way.
    let _ = BufReader::new(&oldest).read_to_string(&mut told);
    assert!(started.elapsed() < Duration::from_secs(2), "the oldest was kept {:?}", started.elapsed());
    assert_eq!(told.trim_end(), json!({"ok": false, "error": BUSY}).to_string());
    newer.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let e = (&newer).read(&mut [0u8; 8]).unwrap_err();
    assert!(matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "the newer one is still waiting: {e}");
}

#[test]
fn the_authenticated_limit_is_the_apps_and_zero_is_one() {
    assert_eq!(AuthLimits::default().max_authenticated, 8);
    let gate = Gate::with_limits(test_token(), AuthLimits { max_authenticated: 0, ..AuthLimits::default() });
    assert_eq!(gate.limits().max_authenticated, 1);
}

/// The review's proof: the owner wrote the right token, then a stranger took its waiting place
/// before the owner's thread read it. Who proved the token is not "waiting" any more.
#[test]
fn a_connection_let_go_after_its_token_arrived_still_gets_in() {
    let token = test_token();
    let gate = Gate::with_limits(token.clone(), AuthLimits { max_pending: 1, ..AuthLimits::default() });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let mut owner = TcpStream::connect(at).unwrap();
    owner.set_read_timeout(Some(PATIENCE)).unwrap();
    writeln!(owner, "{}", auth_line(1, &token)).unwrap();
    let owner_side = listener.accept().unwrap().0;
    owner_side.set_read_timeout(Some(PATIENCE)).unwrap();
    // The token is in the socket before anything else happens.
    owner_side.peek(&mut [0u8]).unwrap();
    let owner_admitted = gate.admit(owner_side);
    let _stranger = TcpStream::connect(at).unwrap();
    let _stranger_admitted = gate.admit(listener.accept().unwrap().0);

    let conn = owner_admitted.handshake();

    assert!(conn.is_ok(), "{:?}", conn.err());
    let mut line = String::new();
    BufReader::new(&owner).read_line(&mut line).unwrap();
    assert!(line.contains("\"authenticated\":true"), "{line}");
}

/// Connections that never send a byte, each letting the one before it go, while every one let go
/// would drain for a long grace: only `max_handshakes - max_pending` drain; the others are
/// answered `busy` and closed at once, and every new connection still gets a place.
#[test]
fn past_the_drain_places_a_connection_let_go_is_closed_without_draining() {
    let limits = AuthLimits { max_pending: 1, max_handshakes: 2, refused_grace: Duration::from_secs(3), ..AuthLimits::default() };
    let (gate, events) = watched(test_token(), limits);
    let at = serve_gate(&gate);
    let first = TcpStream::connect(at).unwrap();
    until("one waiting", || gate.pending() == 1);
    let second = TcpStream::connect(at).unwrap();
    until("the first let go and draining", || gate.draining() == 1);
    let more: Vec<TcpStream> = (0..4).map(|_| TcpStream::connect(at).unwrap()).collect();
    // `second` and the first three of `more` were let go with the one drain place taken.
    for (n, s) in std::iter::once(&second).chain(&more[..3]).enumerate() {
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut told = String::new();
        let started = Instant::now();
        let _ = BufReader::new(s).read_to_string(&mut told);
        assert!(started.elapsed() < Duration::from_millis(1500), "connection {n} was kept {:?}", started.elapsed());
        assert!(told.is_empty() || told.contains("busy"), "connection {n}: {told:?}");
    }
    assert_eq!(gate.draining(), 1, "only the first drains");
    assert_eq!(gate.pending(), 1, "the newest has its place");
    wait_for(&events, "a connection closed without the drain", |e| matches!(e, GateEvent::ClosedWithoutDrain));
    drop(first);
}

/// A request loop that panics still gives its authenticated place back.
#[test]
fn a_panic_in_the_request_loop_gives_the_place_back() {
    let token = test_token();
    let gate = Gate::with_limits(token.clone(), AuthLimits { max_authenticated: 1, ..AuthLimits::default() });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let looping = gate.clone();
    std::thread::spawn(move || {
        looping.accept_loop(listener, |mut reader: BufReader<ControlStream>, mut writer: ControlStream| {
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok_and(|n| n > 0) && line.contains("panic") {
                panic!("the app's request loop failed");
            }
            let _ = writeln!(writer, "{}", json!({"id": 1, "ok": true, "result": "fine"}));
        });
    });
    let mut first = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())).unwrap();
    assert!(first.call("panic", json!({})).is_err());
    until("the place given back after the panic", || gate.authenticated() == 0);
    let mut second = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).unwrap();
    assert_eq!(second.call("doc.inspect", json!({})).unwrap(), json!("fine"));
}

/// `spawn` serves on a thread of its own, and stopping it closes the listener: the channel no
/// longer authenticates anyone.
#[test]
fn spawn_serves_until_its_loop_is_stopped() {
    let token = test_token();
    let (gate, events) = watched(token.clone(), AuthLimits::default());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate
        .spawn(listener, |mut reader: BufReader<ControlStream>, mut writer: ControlStream| {
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let _ = writeln!(writer, "{}", json!({"id": req["id"], "ok": true, "result": req["method"]}));
                line.clear();
            }
        })
        .unwrap();
    assert_eq!(running.addr(), at);
    let mut remote = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())).unwrap();
    assert_eq!(remote.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    running.stop().unwrap();
    wait_for(&events, "the loop stopped", |e| matches!(e, GateEvent::Stopped));
    let after = TcpStream::connect_timeout(&at, Duration::from_millis(500));
    assert!(after.is_err(), "the listener still takes connections");
}

/// The gate's `refused_grace` reaches the app's own refusals: the drain waits that long for a
/// client that neither reads nor closes.
#[test]
fn the_apps_refusal_drains_for_the_gates_grace() {
    let token = test_token();
    let grace = Duration::from_millis(600);
    let gate = Gate::with_limits(token.clone(), AuthLimits { refused_grace: grace, ..AuthLimits::default() });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let (tx, took) = channel();
    let tx = Mutex::new(tx);
    let refusing = gate.clone();
    let _running = gate
        .spawn(listener, move |mut reader: BufReader<ControlStream>, mut writer: ControlStream| {
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let started = Instant::now();
            refusing.refuse_and_close(&mut reader, &mut writer, "request line too long");
            let _ = tx.lock().unwrap().send(started.elapsed());
        })
        .unwrap();
    let mut client = TcpStream::connect(at).unwrap();
    writeln!(client, "{}\n{}", auth_line(1, &token), json!({"id": 2, "method": "x"})).unwrap();
    let elapsed = took.recv_timeout(PATIENCE).unwrap();
    assert!(elapsed >= grace - Duration::from_millis(50), "drained {elapsed:?}");
    drop(client);
}

/// N1: connections that never send a byte keep arriving (each one lets an older one go), and the
/// token's owner, with the default limits, is never turned away by the gate. The flood pauses a
/// few milliseconds between connections, so the system's queue of connections to accept is not
/// what is measured: an owner's connection that expires there is tried again, and only the gate's
/// answers (busy, refused, a reset) count as being kept out. Threads stay under the ceiling.
#[test]
fn the_owner_always_gets_in_while_silent_connections_flood_the_port() {
    const FLOODERS: usize = 4;
    const PAUSE: Duration = Duration::from_millis(3);
    const ATTEMPTS: usize = 25;
    let token = test_token();
    let (at, gate) = app(token.clone(), AuthLimits::default());
    let limits = gate.limits();
    let stop = Arc::new(AtomicBool::new(false));
    let opened = Arc::new(AtomicUsize::new(0));
    // The flood ends with the test, or after this long whatever happens.
    let flood_ends = Instant::now() + Duration::from_secs(60);
    let flood: Vec<_> = (0..FLOODERS)
        .map(|_| {
            let (stop, opened) = (Arc::clone(&stop), Arc::clone(&opened));
            std::thread::spawn(move || {
                // The most recent ones are kept open; the oldest are closed to keep handles bounded.
                let mut held = std::collections::VecDeque::new();
                while !stop.load(Ordering::Acquire) && Instant::now() < flood_ends {
                    if let Ok(s) = TcpStream::connect_timeout(&at, Duration::from_secs(1)) {
                        held.push_back(s);
                        opened.fetch_add(1, Ordering::AcqRel);
                    }
                    if held.len() > 300 {
                        held.pop_front();
                    }
                    std::thread::sleep(PAUSE);
                }
            })
        })
        .collect();
    let sampler = {
        let (stop, gate) = (Arc::clone(&stop), gate.clone());
        std::thread::spawn(move || {
            let mut peak = (0, 0, 0);
            while !stop.load(Ordering::Acquire) {
                peak = (peak.0.max(gate.pending()), peak.1.max(gate.draining()), peak.2.max(gate.handshakes()));
                std::thread::sleep(Duration::from_millis(1));
            }
            peak
        })
    };
    until("the flood is on", || opened.load(Ordering::Acquire) >= 100);
    let started = opened.load(Ordering::Acquire);
    let tries_started = Instant::now();
    let (mut failures, mut expired) = (Vec::new(), 0);
    for attempt in 0..ATTEMPTS {
        let give_up = Instant::now() + Duration::from_secs(20);
        loop {
            match Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())) {
                Ok(mut owner) => {
                    assert_eq!(owner.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
                    break;
                }
                // The system's queue, not the gate: tried again.
                Err(ConnectError::NotListening(_) | ConnectError::ConnectTimedOut(_) | ConnectError::TimedOut(_)) if Instant::now() < give_up => {
                    expired += 1;
                }
                Err(e) => {
                    failures.push(format!("attempt {attempt}: {e}"));
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let during = opened.load(Ordering::Acquire) - started;
    let took = tries_started.elapsed();
    stop.store(true, Ordering::Release);
    for f in flood {
        f.join().unwrap();
    }
    let (pending, draining, live) = sampler.join().unwrap();
    eprintln!(
        "flood: {during} silent connections in {took:?} ({:.0}/s) while the owner tried {ATTEMPTS} times ({expired} expired and tried again); peaks: {pending} waiting, {draining} draining, {live} live handshakes",
        during as f64 / took.as_secs_f64()
    );
    assert!(failures.is_empty(), "the gate kept the owner out {} of {ATTEMPTS} times: {failures:?}", failures.len());
    assert!(pending <= limits.max_pending, "{pending} waiting");
    assert!(draining <= limits.max_handshakes - limits.max_pending, "{draining} draining");
    assert!(live <= 4 * limits.max_handshakes, "{live} live handshakes");
}

/// N2: `stop` while real connections keep arriving: one of them may wake the loop before the
/// stop's own connection does, and the stop still succeeds, at once.
#[test]
fn stop_succeeds_while_connections_keep_arriving() {
    for round in 0..15 {
        let gate = Gate::new(test_token());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let running = gate.spawn(listener, |_reader: BufReader<ControlStream>, _writer: ControlStream| {}).unwrap();
        let busy = Arc::new(AtomicBool::new(true));
        let dialers: Vec<_> = (0..6)
            .map(|_| {
                let busy = Arc::clone(&busy);
                std::thread::spawn(move || {
                    while busy.load(Ordering::Acquire) {
                        let _ = TcpStream::connect_timeout(&at, Duration::from_millis(200));
                    }
                })
            })
            .collect();
        until("connections arriving", || gate.handshakes() > 0);
        let started = Instant::now();
        let stopped = running.stop();
        let took = started.elapsed();
        busy.store(false, Ordering::Release);
        for d in dialers {
            d.join().unwrap();
        }
        assert!(stopped.is_ok(), "round {round}: {stopped:?}");
        assert!(took < Duration::from_millis(900), "round {round}: {took:?}");
    }
}

/// N3: stopping the loop closes the port, not the sessions already authenticated.
#[test]
fn an_authenticated_session_is_still_served_after_the_stop() {
    let token = test_token();
    let gate = Gate::new(token.clone());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate
        .spawn(listener, |mut reader: BufReader<ControlStream>, mut writer: ControlStream| {
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let _ = writeln!(writer, "{}", json!({"id": req["id"], "ok": true, "result": req["method"]}));
                line.clear();
            }
        })
        .unwrap();
    let mut remote = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).unwrap();
    assert_eq!(remote.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    running.stop().unwrap();
    assert_eq!(remote.call("doc.save", json!({})).unwrap(), json!("doc.save"), "the session went with the loop");
}

/// N2, the race made certain: the flag is up, a real connection wakes the loop first, the loop
/// ends and closes the port; only then does `stop` dial. It succeeds, without waiting.
#[test]
fn stop_after_a_real_connection_ended_the_loop_succeeds_at_once() {
    let gate = Gate::new(test_token());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate.spawn(listener, |_reader: BufReader<ControlStream>, _writer: ControlStream| {}).unwrap();
    running.raise_flag();
    let _real = TcpStream::connect(at).unwrap();
    until("the loop ended", || running.finished());
    let started = Instant::now();
    let stopped = running.stop();
    assert!(stopped.is_ok(), "{stopped:?}");
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
}

/// L1: the stop's wake-up is refused at once (on Linux a closed port refuses), while the loop,
/// already woken by a real connection, is still on its way out. The stop waits for it.
#[test]
fn stop_waits_for_a_loop_on_its_way_out_when_the_wake_up_is_refused() {
    let gate = Gate::new(test_token()).with_exit_delay(Duration::from_millis(200));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate
        .spawn(listener, |_reader: BufReader<ControlStream>, _writer: ControlStream| {})
        .unwrap()
        .with_dial(|_, _| Err(std::io::ErrorKind::ConnectionRefused.into()));
    running.raise_flag();
    let _real = TcpStream::connect(at).unwrap();
    let started = Instant::now();
    let stopped = running.stop();
    assert!(stopped.is_ok(), "{stopped:?}");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
}

/// L1: a wake-up that fails otherwise, at once, while the loop is on its way out: the stop waits a
/// little for the loop's thread before it calls that an error.
#[test]
fn stop_waits_briefly_for_a_loop_on_its_way_out_when_the_wake_up_fails() {
    let gate = Gate::new(test_token()).with_exit_delay(Duration::from_millis(100));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate
        .spawn(listener, |_reader: BufReader<ControlStream>, _writer: ControlStream| {})
        .unwrap()
        .with_dial(|_, _| Err(std::io::ErrorKind::TimedOut.into()));
    running.raise_flag();
    let _real = TcpStream::connect(at).unwrap();
    let stopped = running.stop();
    assert!(stopped.is_ok(), "{stopped:?}");
}

/// L1: nothing wakes the loop (the wake-up fails, no other connection): the stop says so, within
/// its bound, and the loop ends at its next connection.
#[test]
fn a_stop_that_cannot_wake_the_loop_says_so_in_bounded_time() {
    let gate = Gate::new(test_token());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate
        .spawn(listener, |_reader: BufReader<ControlStream>, _writer: ControlStream| {})
        .unwrap()
        .with_dial(|_, _| Err(std::io::ErrorKind::TimedOut.into()));
    let started = Instant::now();
    let stopped = running.stop();
    assert!(stopped.is_err(), "{stopped:?}");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    // The loop ends at its next connection.
    let _next = TcpStream::connect(at).unwrap();
    until("the port closed", || gate.handshakes() == 0);
}

/// R2: with four times `max_handshakes` handshakes alive, the accepting thread waits: a new
/// connection stays in the system's queue, unanswered and not closed, until some end.
#[test]
fn past_the_thread_ceiling_a_new_connection_waits_for_handshakes_to_end() {
    let limits = AuthLimits { max_pending: 1, max_handshakes: 2, ..AuthLimits::default() };
    let token = test_token();
    let (at, gate) = app(token.clone(), limits);
    let held: Vec<_> = (0..4 * gate.limits().max_handshakes).map(|_| super::super::gate::Live::take(&gate.handshakes)).collect();
    let mut owner = TcpStream::connect(at).unwrap();
    writeln!(owner, "{}", auth_line(1, &token)).unwrap();
    // Not answered while the ceiling holds (nor closed: the read times out).
    owner.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut reader = BufReader::new(owner.try_clone().unwrap());
    let mut answer = String::new();
    let early = reader.read_line(&mut answer);
    assert!(early.as_ref().is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)), "{early:?} {answer:?}");
    assert_eq!(gate.handshakes(), held.len(), "admitted past the ceiling");
    drop(held);
    reader.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
    reader.read_line(&mut answer).unwrap();
    assert!(answer.contains("authenticated"), "{answer:?}");
}

/// R3: an event callback that panics, on the accepting thread too, does not end the loop.
#[test]
fn a_panicking_event_callback_does_not_stop_the_loop() {
    let token = test_token();
    let stopped = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&stopped);
    let gate = Gate::with_limits(token.clone(), AuthLimits { max_pending: 1, ..AuthLimits::default() }).on_event(move |e| {
        if matches!(e, GateEvent::Stopped) {
            seen.store(true, Ordering::Release);
        } else {
            panic!("the app's callback went up in smoke");
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let running = gate
        .spawn(listener, |mut reader: BufReader<ControlStream>, mut writer: ControlStream| {
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let _ = writeln!(writer, "{}", json!({"id": req["id"], "ok": true, "result": req["method"]}));
                line.clear();
            }
        })
        .unwrap();
    // Two silent connections: the second lets the first go, an event on the accepting thread.
    let _first = TcpStream::connect(at).unwrap();
    until("one waiting", || gate.pending() == 1);
    let _second = TcpStream::connect(at).unwrap();
    until("the first let go", || gate.pending() == 1 && gate.handshakes() <= 2);
    let mut owner = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).unwrap();
    assert_eq!(owner.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    running.stop().unwrap();
    assert!(stopped.load(Ordering::Acquire), "no Stopped event");
}
