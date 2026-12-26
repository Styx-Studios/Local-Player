//! Calls a caller can give up: what each outcome says about the app, and what the next call finds.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::call::{Patience, send, wait_for_bytes, write_while};
use super::*;
use crate::control_auth::Token;

const PATIENCE: Duration = Duration::from_secs(5);
/// How long the stand-in app works at most on what it is slow at.
const SLOW: Duration = Duration::from_secs(2);
/// When the tests give up, and well before `SLOW`.
const GIVE_UP: Duration = Duration::from_millis(150);
const QUICK: Duration = Duration::from_millis(1500);

/// A stand-in app without a token. Every request it reads is logged with the number of its
/// connection, then answered by its method: `slow` once released, `half` with the start of the
/// reply and the rest once released, `drip` in small pieces, `close` by closing, `refuse` without
/// an id, `error` with one, `stray` once released with the id of another call, `swell` with a
/// megabyte; anything else at once with its own name.
struct App {
    at: SocketAddr,
    log: Arc<Mutex<Vec<(usize, String)>>>,
    released: Arc<AtomicBool>,
}

impl App {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let app = Self { at, log: Arc::default(), released: Arc::default() };
        let (log, released) = (Arc::clone(&app.log), Arc::clone(&app.released));
        std::thread::spawn(move || {
            for (number, stream) in listener.incoming().enumerate() {
                let Ok(stream) = stream else { return };
                let (log, released) = (Arc::clone(&log), Arc::clone(&released));
                std::thread::spawn(move || serve(&stream, number, &log, &released));
            }
        });
        app
    }

    fn remote(&self) -> Remote {
        Remote::connect(&self.at.to_string()).unwrap()
    }

    fn release(&self) {
        self.released.store(true, Ordering::Release);
    }

    /// What the app read so far.
    fn log(&self) -> Vec<(usize, String)> {
        self.log.lock().unwrap().clone()
    }

    /// Wait until the app has read `n` requests.
    fn has_read(&self, n: usize) {
        let deadline = Instant::now() + PATIENCE;
        while self.log().len() < n {
            assert!(Instant::now() < deadline, "the app read only {:?}", self.log());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn serve(stream: &TcpStream, number: usize, log: &Mutex<Vec<(usize, String)>>, released: &AtomicBool) {
    let wait = || {
        let end = Instant::now() + SLOW;
        while !released.load(Ordering::Acquire) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut reader = BufReader::new(stream);
    let mut out = stream;
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
        let Ok(request) = serde_json::from_str::<Value>(&line) else { return };
        line.clear();
        let method = request["method"].as_str().unwrap_or_default().to_string();
        log.lock().unwrap().push((number, method.clone()));
        let answer = |result: Value| format!("{}\n", json!({"id": request["id"], "ok": true, "result": result}));
        let reply = match method.as_str() {
            "close" => return,
            "refuse" => format!("{}\n", json!({"ok": false, "error": "busy"})),
            "error" => format!("{}\n", json!({"id": request["id"], "ok": false, "error": "nothing selected"})),
            "stray" => format!("{}\n", json!({"id": 999, "ok": true, "result": "stray"})),
            "swell" => answer(json!("x".repeat(1 << 20))),
            _ => answer(json!(method)),
        };
        let written = match method.as_str() {
            "slow" | "stray" => {
                wait();
                out.write_all(reply.as_bytes())
            }
            "half" => {
                let (start, rest) = reply.split_at(8);
                out.write_all(start.as_bytes()).and_then(|()| {
                    wait();
                    out.write_all(rest.as_bytes())
                })
            }
            "drip" => reply.as_bytes().chunks(4).try_for_each(|piece| {
                std::thread::sleep(Duration::from_millis(20));
                out.write_all(piece)
            }),
            _ => out.write_all(reply.as_bytes()),
        };
        if written.is_err() {
            return;
        }
    }
}

/// True from `GIVE_UP` on.
fn soon() -> impl FnMut() -> bool {
    let started = Instant::now();
    move || started.elapsed() >= GIVE_UP
}

fn given_up_after_sending(outcome: &Result<Value, CallError>) -> bool {
    matches!(outcome, Err(CallError::MayHaveRun { given_up: true, .. }))
}

fn given_up_unsent(outcome: &Result<Value, CallError>) -> bool {
    matches!(outcome, Err(CallError::NothingRan { given_up: true, .. }))
}

/// Given up while the app works: said at once, and it may have run. The next call waits for the
/// app to be done with the first, on the same connection, and gets its own reply.
#[test]
fn a_call_given_up_after_it_was_sent_may_have_run_and_the_next_gets_its_own_reply() {
    let app = App::start();
    let mut remote = app.remote();
    let started = Instant::now();
    let given_up = remote.call_cancellable("slow", json!({}), soon());
    assert!(started.elapsed() < QUICK, "{:?}", started.elapsed());
    assert!(given_up_after_sending(&given_up), "{given_up:?}");
    let why = given_up.unwrap_err().to_string();
    assert!(why.contains("cancelled") && why.contains("may have completed") && !why.contains("nothing was sent"), "{why}");

    app.release();
    assert_eq!(remote.call("doc.inspect", json!({})), Ok(json!("doc.inspect")));
    assert_eq!(app.log(), [(0, "slow".to_string()), (0, "doc.inspect".to_string())], "one connection, nothing sent twice");
}

/// Given up while the app still works on an earlier one: never sent, then or later.
#[test]
fn a_call_given_up_in_the_queue_is_never_sent() {
    let app = App::start();
    let mut remote = app.remote();
    let first = remote.call_cancellable("slow", json!({}), soon());
    assert!(given_up_after_sending(&first), "{first:?}");
    let started = Instant::now();
    let queued = remote.call_cancellable("doc.save", json!({}), soon());
    assert!(started.elapsed() < QUICK, "{:?}", started.elapsed());
    assert!(given_up_unsent(&queued), "{queued:?}");
    let why = queued.unwrap_err().to_string();
    assert!(why.contains("cancelled") && why.contains("nothing was sent") && !why.contains("may have completed"), "{why}");

    app.release();
    assert_eq!(remote.call_cancellable("doc.inspect", json!({}), || false), Ok(json!("doc.inspect")));
    assert_eq!(app.log(), [(0, "slow".to_string()), (0, "doc.inspect".to_string())], "doc.save never went out");
}

#[test]
fn a_call_given_up_from_the_start_dials_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut remote = Remote::lazy(&listener.local_addr().unwrap().to_string());
    let outcome = remote.call_cancellable("doc.save", json!({}), || true);
    assert!(given_up_unsent(&outcome), "{outcome:?}");
    assert_eq!(listener.accept().map(|_| ()).unwrap_err().kind(), ErrorKind::WouldBlock, "it connected");
}

/// The port takes the connection and never answers the token: the caller does not wait for the
/// handshake's 30 s.
#[test]
fn a_call_given_up_during_the_handshake_was_not_sent() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap().to_string();
    let mut remote = Remote::lazy_authenticated(&at, TokenSource::Fixed(Token::generate().unwrap())).with_handshake_timeout(SLOW);
    let started = Instant::now();
    let outcome = remote.call_cancellable("doc.save", json!({}), soon());
    assert!(started.elapsed() < QUICK, "{:?}", started.elapsed());
    assert!(given_up_unsent(&outcome), "{outcome:?}");
}

/// Given up with the reply half read: that connection has no next reply to read, so it is dropped,
/// and the next call goes on a fresh one.
#[test]
fn a_reply_given_up_half_way_is_never_taken_for_the_next_one() {
    let app = App::start();
    let mut remote = app.remote();
    let outcome = remote.call_cancellable("half", json!({}), soon());
    assert!(given_up_after_sending(&outcome), "{outcome:?}");
    app.release();
    assert_eq!(remote.call("doc.inspect", json!({})), Ok(json!("doc.inspect")));
    assert_eq!(app.log(), [(0, "half".to_string()), (1, "doc.inspect".to_string())]);
}

/// What comes in place of the reply to a call given up is not that reply: the connection is
/// dropped, and the next call goes on a fresh one.
#[test]
fn another_reply_does_not_settle_the_one_owed() {
    let app = App::start();
    let mut remote = app.remote();
    let outcome = remote.call_cancellable("stray", json!({}), soon());
    assert!(given_up_after_sending(&outcome), "{outcome:?}");
    app.release();
    assert_eq!(remote.call("doc.inspect", json!({})), Ok(json!("doc.inspect")));
    assert_eq!(app.log(), [(0, "stray".to_string()), (1, "doc.inspect".to_string())]);
}

/// Given up in the queue with the reply it waits for half read: it was not sent, on that connection
/// or on another.
#[test]
fn a_call_given_up_in_the_queue_half_way_through_the_reply_owed_is_never_sent() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut remote = Remote::connect(&listener.local_addr().unwrap().to_string()).unwrap();
    let mut app = BufReader::new(listener.accept().unwrap().0);
    app.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
    let first = remote.call_cancellable("slow", json!({}), soon());
    assert!(given_up_after_sending(&first), "{first:?}");
    app.read_line(&mut String::new()).unwrap();

    app.get_mut().write_all(b"{\"id\":1,").unwrap();
    let queued = remote.call_cancellable("doc.save", json!({}), soon());
    assert!(given_up_unsent(&queued), "{queued:?}");
    let mut after = String::new();
    app.read_line(&mut after).unwrap();
    assert_eq!(after, "", "the connection was dropped, with nothing more on it");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().map(|_| ()).unwrap_err().kind(), ErrorKind::WouldBlock, "it went to a new one");
}

/// A callback that panics (caught by the app further up) leaves the call where it was: the next one
/// starts on a fresh connection, never on what that one left.
#[test]
fn a_panic_in_the_callback_does_not_reach_the_next_call() {
    let app = App::start();
    let mut remote = app.remote();
    let mut soon = soon();
    let panicked =
        catch_unwind(AssertUnwindSafe(|| remote.call_cancellable("slow", json!({}), || if soon() { panic!("the test's own") } else { false })));
    assert!(panicked.is_err());
    app.release();
    assert_eq!(remote.call("doc.inspect", json!({})), Ok(json!("doc.inspect")));
    assert_eq!(app.log(), [(0, "slow".to_string()), (1, "doc.inspect".to_string())]);
}

/// The app goes away while the bridge waits for the reply to a call given up: nothing of the next
/// one was sent there, so it goes, once, on a fresh connection.
#[test]
fn the_app_closing_under_a_call_given_up_does_not_fail_the_next() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let mut remote = Remote::connect(&at.to_string()).unwrap();
    let first = listener.accept().unwrap().0;
    let outcome = remote.call_cancellable("slow", json!({}), soon());
    assert!(given_up_after_sending(&outcome), "{outcome:?}");
    BufReader::new(&first).read_line(&mut String::new()).unwrap();
    drop(first);
    let log = Mutex::default();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            let second = listener.accept().unwrap().0;
            serve(&second, 1, &log, &AtomicBool::new(true));
        });
        let result = remote.call_cancellable("doc.save", json!({}), || false);
        drop(remote);
        result
    });
    assert_eq!(result, Ok(json!("doc.save")));
    assert_eq!(*log.lock().unwrap(), [(1, "doc.save".to_string())]);
}

/// A connection that fails mid-call: it may have run, nobody gave it up, and it is not sent again.
#[test]
fn a_failure_after_the_call_was_sent_is_told_apart_and_never_replayed() {
    let app = App::start();
    let mut remote = app.remote();
    let outcome = remote.call_cancellable("close", json!({}), || false);
    assert!(matches!(outcome, Err(CallError::MayHaveRun { given_up: false, .. })), "{outcome:?}");
    app.has_read(1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(app.log(), [(0, "close".to_string())]);
}

#[test]
fn an_answer_and_a_refusal_are_told_apart() {
    let app = App::start();
    let mut remote = app.remote();
    assert_eq!(remote.call_cancellable("error", json!({}), || false), Err(CallError::Answered("nothing selected".into())));
    let refused = remote.call_cancellable("refuse", json!({}), || false);
    assert!(matches!(&refused, Err(CallError::NothingRan { given_up: false, why }) if why.contains("busy")), "{refused:?}");
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let unreachable = Remote::lazy(&nobody).call_cancellable("doc.save", json!({}), || false);
    assert!(matches!(&unreachable, Err(CallError::NothingRan { given_up: false, why }) if why.contains("nothing was sent")), "{unreachable:?}");
}

/// Looking whether to give up between the pieces of a reply loses none of it.
#[test]
fn a_reply_that_comes_slowly_or_large_arrives_whole() {
    let app = App::start();
    let mut remote = app.remote();
    assert_eq!(remote.call_cancellable("drip", json!({}), || false), Ok(json!("drip")));
    let swell = remote.call_cancellable("swell", json!({}), || false).unwrap();
    assert_eq!(swell.as_str().map(str::len), Some(1 << 20));
    let big = json!({"pad": "y".repeat(3 << 20)});
    assert_eq!(remote.call_cancellable("doc.save", big, || false), Ok(json!("doc.save")), "a large request too");
    assert_eq!(app.log().iter().filter(|(connection, _)| *connection == 0).count(), 3);
}

/// An app that takes the connection and reads nothing does not hold the caller of a large request.
/// Where the wait is, is the system's choice: Linux takes part of the line, Windows all of it, so
/// on Windows this one waits for the reply (the tests below are about the sending).
#[test]
fn a_large_call_to_an_app_that_reads_nothing_can_be_given_up() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut remote = Remote::connect(&listener.local_addr().unwrap().to_string()).unwrap();
    let _silent = listener.accept().unwrap().0;
    let started = Instant::now();
    let outcome = remote.call_cancellable("doc.save", json!({"pad": "z".repeat(32 << 20)}), soon());
    assert!(started.elapsed() < PATIENCE, "{:?}", started.elapsed());
    assert!(given_up_after_sending(&outcome), "{outcome:?}");
}

/// Fill `stream`'s buffers, both ends of the connection, until the system takes no more: a write
/// then waits for the peer to read. (Windows takes a whole write while there is any room, so one
/// large write proves nothing there.)
fn fill(stream: &ControlStream) {
    stream.set_nonblocking(true).unwrap();
    let mut refused_since: Option<Instant> = None;
    let deadline = Instant::now() + PATIENCE;
    // The system may still move bytes to the peer's end: full once it refuses for a while.
    while refused_since.is_none_or(|since| since.elapsed() < Duration::from_millis(200)) {
        assert!(Instant::now() < deadline, "the buffers never fill");
        match (&**stream).write(&[b' '; 1024]) {
            Ok(_) => refused_since = None,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                refused_since.get_or_insert_with(Instant::now);
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    }
    stream.set_nonblocking(false).unwrap();
}

/// A connection with full buffers, whose peer reads nothing and closes after `SLOW`: a write that
/// cannot be given up ends there, and fails the test instead of holding it.
fn stuck() -> ControlStream {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = ControlStream::from(TcpStream::connect(listener.local_addr().unwrap()).unwrap());
    let peer = listener.accept().unwrap().0;
    fill(&stream);
    std::thread::spawn(move || {
        std::thread::sleep(SLOW);
        drop(peer);
    });
    stream
}

#[test]
fn sending_into_full_buffers_can_be_given_up_with_nothing_sent() {
    let mut stream = stuck();
    let (started, mut soon) = (Instant::now(), soon());
    let mut patience = Patience::until(&mut soon);
    let (e, went_out) = send(&mut stream, b"{}\n", &mut patience).unwrap_err();
    assert!(patience.over() && started.elapsed() < QUICK, "{e} after {:?}", started.elapsed());
    assert!(!went_out, "the system took none of it");
}

/// The same through the bridge: given up there, the call was never sent.
#[test]
fn a_call_given_up_before_the_system_takes_any_of_it_was_not_sent() {
    let stream = stuck();
    let mut remote = Remote::lazy("127.0.0.1:1");
    remote.conn = Some((BufReader::new(stream.clone()), stream));
    let started = Instant::now();
    let outcome = remote.call_cancellable("doc.save", json!({}), soon());
    assert!(started.elapsed() < QUICK, "{:?}", started.elapsed());
    assert!(given_up_unsent(&outcome), "{outcome:?}");
    assert!(remote.conn.is_none(), "a connection in that state is dropped");
}

/// A writer that does what it is told, one step for each write.
struct Told {
    steps: std::vec::IntoIter<Result<usize, ErrorKind>>,
    taken: Vec<u8>,
}

impl Write for Told {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.steps.next().unwrap_or(Err(ErrorKind::WouldBlock))?.min(buf.len());
        self.taken.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// How much went out decides what the caller is told, on every way a write ends.
#[test]
fn a_write_cut_short_says_whether_any_of_it_went_out() {
    let blocked = || Err(ErrorKind::WouldBlock);
    let cases = [
        ("given up at once", vec![], "", Some((ErrorKind::Other, false))),
        ("given up half way", vec![Ok(3), blocked(), Ok(1)], "0123", Some((ErrorKind::Other, true))),
        ("nothing taken", vec![Ok(0)], "", Some((ErrorKind::WriteZero, false))),
        ("nothing more taken", vec![Ok(2), Ok(0)], "01", Some((ErrorKind::WriteZero, true))),
        ("failed at once", vec![Err(ErrorKind::ConnectionReset)], "", Some((ErrorKind::ConnectionReset, false))),
        ("failed half way", vec![Ok(5), Err(ErrorKind::ConnectionReset)], "01234", Some((ErrorKind::ConnectionReset, true))),
        ("whole, in pieces", vec![Ok(4), blocked(), Err(ErrorKind::Interrupted), Ok(100)], "0123456789", None),
    ];
    for (what, steps, taken, expected) in cases {
        let mut out = Told { steps: steps.into_iter(), taken: vec![] };
        let mut soon = soon();
        let outcome = write_while(&mut out, b"0123456789", &mut Patience::until(&mut soon));
        assert_eq!(outcome.err().map(|(e, went_out)| (e.kind(), went_out)), expected, "{what}");
        assert_eq!(out.taken, taken.as_bytes(), "{what}");
    }
}

/// What the caller is told of a line that did not go out whole. (On Windows no real connection takes
/// part of a line, so this is where it is pinned there.)
#[test]
fn a_line_cut_short_is_not_sent_only_when_none_of_it_went_out() {
    let remote = Remote::lazy("127.0.0.1:1");
    let e = std::io::Error::from(ErrorKind::ConnectionReset);
    let told = |went_out, given_up| remote.cut_short("doc.save", &e, went_out, given_up);
    assert!(matches!(told(false, true), CallError::NothingRan { given_up: true, .. }));
    assert!(matches!(told(true, true), CallError::MayHaveRun { given_up: true, .. }));
    assert!(matches!(told(true, false), CallError::MayHaveRun { given_up: false, .. }));
    assert!(matches!(told(false, false), CallError::MayHaveRun { given_up: false, .. }), "a failure is never taken for a sure thing");
}

/// The wait asks its caller often by shortening the socket's read timeout, and puts it back also
/// when the callback panics.
#[test]
fn a_panic_while_waiting_puts_the_read_timeout_back() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut callback = || panic!("the test's own");
    let panicked = catch_unwind(AssertUnwindSafe(|| wait_for_bytes(&stream, PATIENCE, &mut Patience::until(&mut callback))));
    assert!(panicked.is_err());
    assert_eq!(stream.read_timeout().unwrap(), Some(PATIENCE));
}
