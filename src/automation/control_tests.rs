//! The control channel's tests: the gate in front of the window's dispatch. Every token lives in a
//! `TestTokenDir` (removed when the test ends, also when an assertion fails), never in the user's
//! profile, and no test reads `LOCALPLAYER_CONTROL_TOKEN` or port 7979. Limits are short, so no test
//! waits for the 10 s handshake timeout.

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use craft_mcp::control_auth::testing::TestTokenDir;
use craft_mcp::control_auth::{BUSY_CONNECTIONS, ConnectError, REFUSED, TokenSource};
use craft_mcp::remote::Remote;

use super::*;
use crate::automation::session::Session;

/// Limits for a test: a handshake gives up after 2 s and a refusal drains for 50 ms.
fn short() -> AuthLimits {
    AuthLimits { timeout: Duration::from_secs(2), refused_grace: Duration::from_millis(50), ..AuthLimits::default() }
}

/// The channel on a free port with a generated token written under `tmp` (what `--control` does
/// with the user's folder).
fn start_in(tmp: &TestTokenDir, limits: AuthLimits) -> Control {
    Control::start_with(0, limits, |listener| tmp.establish(listener, None)).expect("a free loopback port")
}

/// What `mcp --connect` sends, read from `tmp`'s folder only.
fn lookup_in(tmp: &TestTokenDir) -> TokenSource {
    TestTokenDir::lookup(&channel_name().expect("the channel name"), tmp.tokens())
}

fn addr(control: &Control) -> String {
    format!("127.0.0.1:{}", control.port())
}

/// Answer requests with `session` until `until` holds, so a test is not a busy loop.
fn answer(control: &mut Control, session: &mut Session, until: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !until() {
        assert!(Instant::now() < deadline, "the control channel never answered");
        control.pump(|method, params| session.call(method, params));
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Pump the channel for a while with a dispatch that records every call: what a refused
/// connection sent must never get here.
fn calls_while_pumping(control: &mut Control, for_how_long: Duration) -> Vec<String> {
    let mut calls = vec![];
    let until = Instant::now() + for_how_long;
    while Instant::now() < until {
        control.pump(|method, _| {
            calls.push(method.to_string());
            Ok(Value::Null)
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    calls
}

/// Everything the server sends until it closes the connection.
fn read_until_closed(stream: &TcpStream) -> String {
    stream.set_read_timeout(Some(Duration::from_secs(10))).expect("read timeout");
    let mut all = String::new();
    BufReader::new(stream.try_clone().expect("clone")).read_to_string(&mut all).expect("the server closes");
    all
}

/// Run `call` on a client thread while the window pumps with a fresh session; its result.
fn with_window<T: Send + 'static>(control: &mut Control, call: impl FnOnce() -> T + Send + 'static) -> T {
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let client = std::thread::spawn(move || {
        let out = call();
        flag.store(true, Ordering::SeqCst);
        out
    });
    let mut session = Session::new(None);
    answer(control, &mut session, || done.load(Ordering::SeqCst));
    client.join().expect("the client thread")
}

const RUN: &str = r#"{"id":2,"method":"command.execute","params":{"command":"playlist.clear"}}"#;

#[test]
fn a_connection_without_the_token_is_refused_and_runs_nothing() {
    let tmp = TestTokenDir::new("no-auth").expect("temp folder");
    let mut control = start_in(&tmp, short());
    let mut stream = TcpStream::connect(("127.0.0.1", control.port())).expect("connect");
    // A command as the first line, and another after it: neither may run.
    stream.write_all(format!("{RUN}\n{RUN}\n").as_bytes()).expect("write");
    let replies = read_until_closed(&stream);
    assert_eq!(replies.lines().collect::<Vec<_>>(), [json!({"ok": false, "error": REFUSED}).to_string()]);
    assert_eq!(calls_while_pumping(&mut control, Duration::from_millis(300)), Vec::<String>::new());
}

#[test]
fn a_wrong_token_is_refused_and_the_request_behind_it_never_runs() {
    let tmp = TestTokenDir::new("wrong").expect("temp folder");
    let mut control = start_in(&tmp, short());
    let mut stream = TcpStream::connect(("127.0.0.1", control.port())).expect("connect");
    // The request pipelined after the token, in the same write.
    let auth = json!({"id": 1, "method": "auth", "params": {"token": "not-the-token-of-this-run-0123456789"}});
    stream.write_all(format!("{auth}\n{RUN}\n").as_bytes()).expect("write");
    let replies = read_until_closed(&stream);
    assert_eq!(replies.lines().collect::<Vec<_>>(), [json!({"ok": false, "error": REFUSED}).to_string()]);
    assert_eq!(calls_while_pumping(&mut control, Duration::from_millis(300)), Vec::<String>::new());
    // A client with the wrong token is told so, and sends nothing after it.
    let wrong = TokenSource::Fixed(Token::parse("not-the-token-of-this-run-0123456789").expect("a token"));
    let refused = Remote::connect_authenticated(&addr(&control), wrong).expect_err("refused");
    assert!(matches!(refused, ConnectError::Refused), "{refused}");
    assert_eq!(calls_while_pumping(&mut control, Duration::from_millis(300)), Vec::<String>::new());
}

#[test]
fn the_right_token_is_served_with_the_request_sent_alongside_it() {
    let tmp = TestTokenDir::new("right").expect("temp folder");
    let mut control = start_in(&tmp, short());
    let token = tmp.tokens().read_port(control.port()).expect("the token file of the real port");
    let mut stream = TcpStream::connect(("127.0.0.1", control.port())).expect("connect");
    let auth = json!({"id": 1, "method": "auth", "params": {"token": token.as_str()}});
    let list = json!({"id": 2, "method": "command.list", "params": {"filter": "playlist"}});
    stream.write_all(format!("{auth}\n{list}\n").as_bytes()).expect("write");
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut accepted = String::new();
    reader.read_line(&mut accepted).expect("the handshake reply");
    assert_eq!(serde_json::from_str::<Value>(accepted.trim()).expect("JSON"), json!({"id": 1, "ok": true, "result": {"authenticated": true}}));
    let reply = with_window(&mut control, move || {
        let mut reply = String::new();
        reader.read_line(&mut reply).expect("the command's reply");
        reply
    });
    let reply: Value = serde_json::from_str(reply.trim()).expect("JSON");
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"][0]["id"], "playlist.add_file", "{reply}");
}

#[test]
fn a_request_is_answered_over_loopback_after_the_token() {
    let tmp = TestTokenDir::new("remote").expect("temp folder");
    let mut control = start_in(&tmp, short());
    let media = tmp.path().join("media");
    std::fs::create_dir_all(&media).expect("media folder");
    std::fs::write(media.join("a.mp4"), b"not really media").expect("a media name");
    let (to, source, path) = (addr(&control), lookup_in(&tmp), media.to_string_lossy().to_string());
    let (listed, added, refused) = with_window(&mut control, move || {
        let mut remote = Remote::connect_authenticated(&to, source).expect("the channel listens and takes the token");
        let listed = remote.call("command.list", json!({"filter": "playlist"})).expect("command.list");
        let added = remote.call("command.execute", json!({"command": "playlist.add_folder", "params": {"path": path}})).expect("add");
        // A method the app has not is an error, not a dropped connection.
        let refused = remote.call("nope.nothing", json!({})).expect_err("unknown method");
        (listed, added, refused)
    });
    assert_eq!(listed[0]["id"], "playlist.add_file");
    assert_eq!(added["state"]["count"], 1);
    assert!(refused.contains("unknown method"), "{refused}");
}

#[test]
fn port_zero_writes_the_token_file_of_the_real_port_and_closing_removes_it() {
    let tmp = TestTokenDir::new("file").expect("temp folder");
    let control = start_in(&tmp, short());
    let port = control.port();
    assert_ne!(port, 0);
    let file = tmp.tokens().file_for_port(port);
    assert_eq!(control.token_file(), Some(file.as_path()));
    assert!(file.is_file(), "{}", file.display());
    assert!(tmp.tokens().read_port(port).is_ok(), "a client finds the token for the real port");
    drop(control);
    assert!(!file.exists(), "the file goes with the channel: {}", file.display());
    // And the loop stopped: the port is free again.
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok(), "the listener was closed");
}

#[test]
fn a_chosen_token_writes_no_file_and_is_the_one_required() {
    let tmp = TestTokenDir::new("chosen").expect("temp folder");
    let chosen = Token::parse("a-token-the-user-chose-0123456789").expect("a token");
    let given = chosen.clone();
    let mut control = Control::start_with(0, short(), |listener| tmp.establish(listener, Some(given))).expect("a free port");
    assert_eq!(control.token_file(), None);
    assert!(!tmp.tokens().file_for_port(control.port()).exists());
    let to = addr(&control);
    let listed = with_window(&mut control, move || {
        let mut remote = Remote::connect_authenticated(&to, TokenSource::Fixed(chosen)).expect("the chosen token");
        remote.call("command.list", json!({"brief": true}))
    });
    assert!(listed.is_ok(), "{listed:?}");
}

#[test]
fn without_a_token_the_channel_never_opens() {
    let mut bound = 0;
    let failed = Control::start_with(0, short(), |listener| {
        bound = listener.local_addr()?.port();
        // No chosen token and no folder to write a generated one to.
        ServerToken::establish_with(listener, None, None)
    });
    let Err(e) = failed else { panic!("a channel without a token must not open") };
    assert!(e.contains("control token") && e.contains("stays closed"), "{e}");
    assert_ne!(bound, 0);
    // The port was let go: nothing listens there.
    assert!(TcpListener::bind(("127.0.0.1", bound)).is_ok(), "the listener was closed");
}

#[test]
fn a_bad_line_after_the_token_is_refused_and_the_channel_keeps_its_port() {
    let tmp = TestTokenDir::new("bad-line").expect("temp folder");
    let control = start_in(&tmp, short());
    let port = control.port();
    let token = tmp.tokens().read_port(port).expect("the token file");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let auth = json!({"id": 1, "method": "auth", "params": {"token": token.as_str()}});
    // A request pipelined after the bad line must not run either.
    stream.write_all(format!("{auth}\nnot json\n{RUN}\n").as_bytes()).expect("write");
    let replies = read_until_closed(&stream);
    let lines: Vec<&str> = replies.lines().collect();
    assert_eq!(lines.len(), 2, "{replies}");
    assert!(lines[0].contains("\"authenticated\":true"), "{replies}");
    assert!(lines[1].contains("\"ok\":false") && lines[1].contains("bad request JSON"), "{replies}");
    // The listener is still there for the next client.
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
}

#[test]
fn the_port_is_loopback_only_and_taken_ports_are_reported() {
    let tmp = TestTokenDir::new("taken").expect("temp folder");
    let control = start_in(&tmp, short());
    match Control::start_with(control.port(), short(), |listener| tmp.establish(listener, None)) {
        Ok(_) => panic!("the port is taken, so a second listener cannot have it"),
        Err(e) => assert!(e.contains("cannot listen on 127.0.0.1"), "{e}"),
    }
    // The first channel's token file is still its own.
    assert!(control.token_file().is_some_and(Path::is_file));
}

/// Eight authenticated connections at once: the ninth, with the right token and a request in the
/// same write, gets only the `busy` line, in words, and its request never reaches the window.
#[test]
fn the_ninth_authenticated_connection_is_refused_and_runs_nothing() {
    let tmp = TestTokenDir::new("ninth").expect("temp folder");
    let mut control = start_in(&tmp, short());
    let max = short().max_authenticated;
    assert_eq!(max, 8, "the window serves eight at once");
    let held: Vec<Remote> =
        (0..max).map(|n| Remote::connect_authenticated(&addr(&control), lookup_in(&tmp)).unwrap_or_else(|e| panic!("connection {n}: {e}"))).collect();
    let token = tmp.tokens().read_port(control.port()).expect("the token file");
    let mut ninth = TcpStream::connect(("127.0.0.1", control.port())).expect("connect");
    let auth = json!({"id": 1, "method": "auth", "params": {"token": token.as_str()}});
    ninth.write_all(format!("{auth}\n{RUN}\n").as_bytes()).expect("write");
    let replies = read_until_closed(&ninth);
    assert_eq!(replies.lines().collect::<Vec<_>>(), [json!({"ok": false, "error": BUSY_CONNECTIONS}).to_string()]);
    assert_eq!(calls_while_pumping(&mut control, Duration::from_millis(300)), Vec::<String>::new());
    // A place freed is a place taken again.
    drop(held);
    let to = addr(&control);
    let source = lookup_in(&tmp);
    let again = with_window(&mut control, move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match Remote::connect_authenticated(&to, source.clone()) {
                Ok(mut remote) => return remote.call("command.list", json!({"brief": true})),
                // The held connections' threads notice the close and give their places back.
                Err(ConnectError::Busy(_)) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(e.to_string()),
            }
        }
    });
    assert!(again.is_ok(), "{again:?}");
}

/// Connections that never send a line do not keep the token's owner out: more of them than the
/// gate has waiting places, and the owner still gets in and is served.
#[test]
fn silent_connections_do_not_keep_the_owner_out() {
    let tmp = TestTokenDir::new("silent").expect("temp folder");
    let limits = AuthLimits { max_pending: 2, timeout: Duration::from_secs(5), ..short() };
    let mut control = start_in(&tmp, limits);
    let silent: Vec<TcpStream> = (0..6).map(|_| TcpStream::connect(("127.0.0.1", control.port())).expect("a silent connection")).collect();
    let (to, source) = (addr(&control), lookup_in(&tmp));
    let listed = with_window(&mut control, move || {
        let mut remote = Remote::connect_authenticated(&to, source).map_err(|e| e.to_string())?;
        remote.call("command.list", json!({"filter": "playlist"}))
    });
    assert_eq!(listed.expect("the owner is served")[0]["id"], "playlist.add_file");
    drop(silent);
}

#[test]
fn the_token_variable_is_a_token_or_unset() {
    // The name `main` takes out of the environment, and how the suite reads its value.
    let name = channel_name().expect("the channel name");
    assert_eq!(name.env_var(), "LOCALPLAYER_CONTROL_TOKEN");
    assert!(name.token_from_variable(None).expect("unset").is_none());
    assert!(name.token_from_variable(Some("   ".into())).expect("blank").is_none());
    let token = name.token_from_variable(Some("a-token-the-user-chose-0123456789".into())).expect("a token");
    assert_eq!(token, Some(Token::parse("a-token-the-user-chose-0123456789").expect("a token")));
    let e = name.token_from_variable(Some("short".into())).expect_err("too short");
    assert!(e.contains("LOCALPLAYER_CONTROL_TOKEN") && e.contains("16 bytes") && !e.contains("short"), "{e}");
}

/// A request counts as being answered from its arrival until its reply is written, but not for ever.
#[test]
fn a_request_is_being_answered_until_its_reply_is_written() {
    let tmp = TestTokenDir::new("answering").expect("temp folder");
    let mut control = start_in(&tmp, short());
    let wait_for = |control: &Control, answering: bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while control.is_answering() != answering {
            assert!(Instant::now() < deadline, "is_answering never became {answering}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    assert!(!control.is_answering());
    let (to, source) = (addr(&control), lookup_in(&tmp));
    let client = std::thread::spawn(move || {
        let mut remote = Remote::connect_authenticated(&to, source).expect("the channel");
        let reply = remote.call("app.info", json!({}));
        (remote, reply)
    });
    // It waits for the window, which has not looked yet.
    wait_for(&control, true);
    assert!(!control.answering.is_any(Duration::ZERO), "a limit that has passed");
    let mut session = Session::new(None);
    answer(&mut control, &mut session, || client.is_finished());
    let (_remote, reply) = client.join().expect("the client");
    assert_eq!(reply.expect("a reply")["id"], "local-player-rs");
    // The connection stays open, and holds nothing.
    wait_for(&control, false);
}

/// The file of the token goes while the port is still taken: another run that got the port in between would have its own
/// file removed.
#[test]
fn the_token_file_goes_before_the_port_is_free() {
    let source = include_str!("control.rs");
    let fields = source.split_once("pub struct Control {").expect("the struct").1;
    let place = |field: &str| fields.find(field).unwrap_or_else(|| panic!("no {field}"));
    assert!(place("    token: ServerToken,") < place("    _accepting: AcceptLoop,"));
}
