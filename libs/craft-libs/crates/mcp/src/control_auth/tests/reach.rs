//! The client's policy: `mcp` with and without `--connect`, the token flags, and errors a caller
//! can tell apart. The "default port" here is a free port of the test's; the environment is the
//! test's own, never the process's.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use super::super::testing::TestTokenDir;
use super::super::{AuthLimits, ChannelName, ClientTokenFlags, ConnectError, Lookup, Token, TokenDir, TokenSource};
use super::gate::serve_on;
use super::{TempDir, test_token};
use serde_json::json;

use crate::remote::{FirstAnswer, Remote, Target, reach_app_in, reach_app_waiting};

fn name() -> ChannelName {
    ChannelName::new("localtest").unwrap()
}

type Env = Vec<(&'static str, OsString)>;

fn env(pairs: Env) -> impl Fn(&str) -> Option<OsString> {
    move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
}

/// A user whose profile is `tmp` (no `XDG_RUNTIME_DIR`), with these other variables.
fn user(tmp: &TempDir, more: Env) -> Env {
    let mut vars: Env = vec![("USERPROFILE", tmp.path().into()), ("HOME", tmp.path().into())];
    vars.extend(more);
    vars
}

/// The folder that user's app writes its token files to.
fn user_dir(tmp: &TempDir) -> TokenDir {
    TokenDir::for_user_in(&name(), cfg!(windows), env(user(tmp, vec![]))).unwrap()
}

/// Write `token` as the app's file for `port` in that user's folder.
fn file_for(tmp: &TempDir, port: u16, token: &Token) {
    let dir = user_dir(tmp);
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.file_for_port(port), token.as_str()).unwrap();
}

/// An address where nothing listens (bound, then let go).
fn nothing_at() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

fn flags(args: &[&str]) -> ClientTokenFlags {
    ClientTokenFlags::take(args.iter().map(|s| (*s).to_string()).collect()).unwrap().0
}

fn headless(target: Result<Target, ConnectError>) -> String {
    match target {
        Ok(Target::Headless { why }) => why,
        Ok(Target::App(remote)) => panic!("connected to {}", remote.addr()),
        Err(e) => panic!("an error, not a headless session: {e:?}"),
    }
}

fn error(target: Result<Target, ConnectError>) -> ConnectError {
    match target {
        Ok(Target::Headless { why }) => panic!("a headless session, not an error: {why}"),
        Ok(Target::App(remote)) => panic!("connected to {}", remote.addr()),
        Err(e) => e,
    }
}

/// A listener at a port of its own that answers nothing: each first line it gets is sent to the
/// receiver, and the connection is held for `hold` before it is dropped.
fn silent_listener(hold: Duration) -> (SocketAddr, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                if reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    let _ = tx.send(line);
                }
                std::thread::sleep(hold);
                drop(stream);
            });
        }
    });
    (at, rx)
}

/// A listener that answers each first line with `answer(line)` and then closes.
fn answering_listener(answer: fn(String) -> String) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut line = String::new();
            let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
            let _ = writeln!(stream, "{}", answer(line.trim_end().to_string()));
        }
    });
    at
}

/// A listener that reports every connection it takes, and answers nothing.
fn counting_listener() -> (SocketAddr, std::sync::mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = tx.send(());
            drop(stream);
        }
    });
    (at, rx)
}

#[test]
fn without_connect_nothing_listening_and_no_token_file_is_headless() {
    let tmp = TempDir::new("reach-none");
    let why = headless(reach_app_in(&name(), None, flags(&[]), &nothing_at().to_string(), env(user(&tmp, vec![]))));
    assert!(!why.is_empty());
}

#[test]
fn without_connect_a_token_file_left_behind_and_nothing_listening_is_headless() {
    let tmp = TempDir::new("reach-stale");
    let at = nothing_at();
    file_for(&tmp, at.port(), &test_token());
    headless(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(user(&tmp, vec![]))));
}

/// A file an earlier run of this app left for the port, and another app (or another run with
/// another token) listening there: not this app's server, so a headless session that says which
/// file was read and why it was not used. The file stays (a run starting now may be rewriting it).
#[test]
fn without_connect_a_file_the_listener_refuses_is_headless_naming_the_file() {
    let tmp = TempDir::new("reach-refused");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, _gate, outcomes) = serve_on(listener, test_token(), AuthLimits::default());
    file_for(&tmp, at.port(), &test_token());
    let why = headless(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(user(&tmp, vec![]))));
    let file = user_dir(&tmp).file_for_port(at.port());
    assert!(why.contains(&file.display().to_string()) && why.contains("did not accept"), "{why}");
    assert!(!why.contains("LOCALTEST_CONTROL_TOKEN"), "this branch never uses the variable: {why}");
    assert_eq!(outcomes.recv_timeout(Duration::from_secs(5)).unwrap(), "refused");
    assert!(file.is_file(), "the file is left alone");
}

/// An app of the suite that has no token yet answers the `auth` line as an unknown method: not this
/// app's server either.
#[test]
fn without_connect_a_listener_that_does_not_speak_auth_is_headless() {
    let tmp = TempDir::new("reach-foreign");
    let at = answering_listener(|_| json!({"id": 0, "ok": false, "error": "unknown method `auth`"}).to_string());
    file_for(&tmp, at.port(), &test_token());
    let why = headless(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(user(&tmp, vec![]))));
    assert!(why.contains("control-") && why.contains("did not accept"), "{why}");
}

#[test]
fn without_connect_an_invalid_variable_is_an_error() {
    let tmp = TempDir::new("reach-bad-env");
    let vars = user(&tmp, vec![("LOCALTEST_CONTROL_TOKEN", "short".into())]);
    let e = error(reach_app_in(&name(), None, flags(&[]), &nothing_at().to_string(), env(vars)));
    assert!(matches!(e, ConnectError::BadToken(_)), "{e:?}");
    let shown = e.to_string();
    assert!(shown.contains("LOCALTEST_CONTROL_TOKEN") && !shown.contains("short"), "{shown}");
}

/// The default port is the whole suite's: whoever listens there may be another app, which must
/// never get this app's variable.
#[test]
fn without_connect_the_variable_never_goes_to_the_default_port() {
    let tmp = TempDir::new("reach-env");
    let (at, lines) = silent_listener(Duration::ZERO);
    let secret = test_token();
    let vars = user(&tmp, vec![("LOCALTEST_CONTROL_TOKEN", secret.as_str().into())]);
    let why = headless(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(vars)));
    assert!(why.contains("LOCALTEST_CONTROL_TOKEN") && why.contains("--connect") && !why.contains(secret.as_str()), "{why}");
    assert!(lines.recv_timeout(Duration::from_millis(300)).is_err(), "something was sent to the default port");
}

/// A port held by something that never answers: given up after the probe (injected here), and a
/// headless session that names the file.
#[test]
fn without_connect_a_port_that_never_answers_is_headless_after_the_probe() {
    let tmp = TempDir::new("reach-silent");
    let (at, _lines) = silent_listener(Duration::from_secs(10));
    file_for(&tmp, at.port(), &test_token());
    let probe = Duration::from_millis(200);
    let started = Instant::now();
    let why = headless(reach_app_waiting(
        &name(),
        None,
        flags(&[]),
        &at.to_string(),
        FirstAnswer { probe, ..FirstAnswer::default() },
        env(user(&tmp, vec![])),
    ));
    let waited = started.elapsed();
    assert!(why.contains("control-") && why.contains("did not answer"), "{why}");
    assert!(waited >= probe && waited < Duration::from_secs(3), "{waited:?}");
}

/// A token chosen on the command line goes only where the user said: with no `--connect` there is
/// no such place, and the default port is the whole suite's.
#[test]
fn a_token_flag_without_connect_is_an_error_that_names_connect() {
    let tmp = TempDir::new("reach-chosen");
    let token = test_token();
    let (at, lines) = silent_listener(Duration::ZERO);
    let named = tmp.path().join("t.token");
    std::fs::write(&named, test_token().as_str()).unwrap();
    for given in [flags(&["--control-token", token.as_str()]), flags(&["--control-token-file", named.to_str().unwrap()])] {
        let e = error(reach_app_in(&name(), None, given, &at.to_string(), env(user(&tmp, vec![]))));
        let shown = e.to_string();
        assert!(shown.contains("--connect") && !shown.contains(token.as_str()), "{shown}");
    }
    assert!(lines.recv_timeout(Duration::from_millis(300)).is_err(), "a chosen token went to the default port");
}

#[test]
fn with_connect_nobody_listening_is_told_apart_from_a_refusal() {
    let tmp = TempDir::new("reach-connect");
    let token = test_token();
    let port = nothing_at().port().to_string();
    let e = error(reach_app_in(&name(), Some(&port), flags(&["--control-token", token.as_str()]), "127.0.0.1:1", env(user(&tmp, vec![]))));
    assert!(e.nobody_listening(), "{e:?}");

    let (at, _gate, _outcomes) = serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), test_token(), AuthLimits::default());
    let port = at.port().to_string();
    let e = error(reach_app_in(&name(), Some(&port), flags(&["--control-token", token.as_str()]), "127.0.0.1:1", env(user(&tmp, vec![]))));
    assert!(matches!(e, ConnectError::Refused) && !e.nobody_listening(), "{e:?}");
}

/// The happy path of `mcp` without `--connect`: this app's file for the default port, this app
/// listening there. The file's token goes, never the variable's (a valid one with another token is
/// set: had it been sent, the app would refuse it). Once the app answered, later reconnections
/// have the usual time, not the probe's.
#[test]
fn without_connect_the_file_token_reaches_the_app_and_the_variable_stays_home() {
    let tmp = TempDir::new("reach-happy");
    let token = test_token();
    let (at, _gate, outcomes) = serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), token.clone(), AuthLimits::default());
    file_for(&tmp, at.port(), &token);
    // A valid variable with another token: were it sent, the app would refuse it.
    let vars = user(&tmp, vec![("LOCALTEST_CONTROL_TOKEN", test_token().as_str().into())]);
    let Ok(Target::App(mut remote)) = reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(vars)) else {
        panic!("the app at the default port, with its file's token")
    };
    assert_eq!(remote.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    assert_eq!(outcomes.recv_timeout(Duration::from_secs(5)).unwrap(), "ok");
    assert_eq!(remote.handshake_timeout(), Some(crate::remote::HANDSHAKE_TIMEOUT));
}

#[test]
fn without_connect_a_busy_app_is_an_error() {
    let tmp = TempDir::new("reach-busy");
    let token = test_token();
    let (at, _gate) = super::serve::app(token.clone(), AuthLimits { max_authenticated: 1, ..AuthLimits::default() });
    let mut holder = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token.clone())).unwrap();
    holder.call("doc.inspect", json!({})).unwrap();
    file_for(&tmp, at.port(), &token);
    let e = error(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(user(&tmp, vec![]))));
    assert!(matches!(e, ConnectError::Busy(_)), "{e:?}");
}

#[test]
fn without_connect_and_no_file_nothing_is_dialed() {
    let tmp = TempDir::new("reach-no-file");
    let (at, connections) = counting_listener();
    let why = headless(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(user(&tmp, vec![]))));
    assert!(why.contains("no control token file") && why.contains("nothing was dialed"), "{why}");
    assert!(connections.recv_timeout(Duration::from_millis(300)).is_err(), "it connected");
}

#[test]
fn with_connect_a_token_file_reaches_the_app() {
    let tmp = TempDir::new("reach-file-connect");
    let token = test_token();
    let (at, _gate, _outcomes) = serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), token.clone(), AuthLimits::default());
    let named = tmp.path().join("t.token");
    std::fs::write(&named, token.as_str()).unwrap();
    let port = at.port().to_string();
    let Ok(Target::App(mut remote)) =
        reach_app_in(&name(), Some(&port), flags(&["--control-token-file", named.to_str().unwrap()]), "127.0.0.1:1", env(user(&tmp, vec![])))
    else {
        panic!("the app at --connect, with the named file's token")
    };
    assert_eq!(remote.call("doc.save", json!({})).unwrap(), json!("doc.save"));
}

/// What the port answers is a stranger's text: the error shows a bounded, printable excerpt, and
/// never one that holds the token the client sent (a listener that echoes it back).
#[test]
fn an_answer_from_the_port_never_reaches_the_error_with_the_token_or_escapes() {
    let tmp = TempDir::new("reach-echo");
    let token = test_token();
    let answers: [fn(String) -> String; 3] = [
        |line: String| json!({"ok": false, "error": format!("\u{1b}[31mecho {line}")}).to_string(),
        |_line: String| json!({"ok": false, "error": format!("\u{1b}]0;title\u{7}{}", "x".repeat(5000))}).to_string(),
        |line: String| format!("not json at all: {line}"),
    ];
    for answer in answers {
        let at = answering_listener(answer);
        let port = at.port().to_string();
        let e = error(reach_app_in(&name(), Some(&port), flags(&["--control-token", token.as_str()]), "127.0.0.1:1", env(user(&tmp, vec![]))));
        let shown = e.to_string();
        let debug = format!("{e:?}");
        for text in [&shown, &debug] {
            assert!(!text.contains(token.as_str()), "the token came back: {text}");
            assert!(!text.chars().any(|c| c.is_control()), "a control character: {text:?}");
            assert!(text.chars().count() < 600, "{} characters", text.chars().count());
        }
    }
}

#[test]
fn with_connect_the_variable_is_used_and_reaches_the_app() {
    let tmp = TempDir::new("reach-env-connect");
    let token = test_token();
    let (at, _gate, outcomes) = serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), token.clone(), AuthLimits::default());
    let vars = user(&tmp, vec![("LOCALTEST_CONTROL_TOKEN", token.as_str().into())]);
    let port = at.port().to_string();
    let Ok(Target::App(mut remote)) = reach_app_in(&name(), Some(&port), flags(&[]), "127.0.0.1:1", env(vars)) else {
        panic!("the app at --connect, with the variable's token")
    };
    assert_eq!(remote.call("doc.inspect", serde_json::json!({})).unwrap(), serde_json::json!("doc.inspect"));
    assert_eq!(outcomes.recv_timeout(Duration::from_secs(5)).unwrap(), "ok");
}

#[test]
fn no_token_to_find_and_a_token_that_cannot_be_used_are_told_apart() {
    let tmp = TempDir::new("reach-kinds");
    let at = nothing_at().to_string();
    let empty = TokenSource::Lookup(Lookup::files_only(&name(), Some(TokenDir::at(tmp.path().join("none")))));
    assert!(matches!(Remote::connect_authenticated(&at, empty).unwrap_err(), ConnectError::NoToken(_)));

    let missing = TokenSource::Lookup(Lookup::files_only(&name(), None).with_file(Some(tmp.path().join("named.token"))));
    assert!(matches!(Remote::connect_authenticated(&at, missing).unwrap_err(), ConnectError::BadToken(_)));

    let dir = TokenDir::at(tmp.path().join("bad"));
    std::fs::create_dir_all(dir.path()).unwrap();
    let port = nothing_at().port();
    std::fs::write(dir.file_for_port(port), "short").unwrap();
    let bad = TokenSource::Lookup(Lookup::files_only(&name(), Some(dir)));
    assert!(matches!(Remote::connect_authenticated(&format!("127.0.0.1:{port}"), bad).unwrap_err(), ConnectError::BadToken(_)));
}

/// On Linux the server writes to `$XDG_RUNTIME_DIR/<app>` when its environment has it, else to
/// `~/.cache/<app>`; a client started from another environment (a service, `sudo -u`, an IDE) may
/// see the other. It looks in both, in the server's order.
#[test]
fn a_client_finds_the_file_in_either_unix_folder() {
    let tmp = TempDir::new("reach-xdg");
    let run = tmp.path().join("run");
    let home = tmp.path().join("home");
    let vars: Env = vec![("XDG_RUNTIME_DIR", run.clone().into()), ("HOME", home.clone().into())];
    for (folder, port) in [(home.join(".cache").join("localtest"), 5), (run.join("localtest"), 6)] {
        let token = test_token();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(TokenDir::at(&folder).file_for_port(port), token.as_str()).unwrap();
        let lookup = TokenSource::Lookup(Lookup::for_app_in(&name(), false, env(vars.clone())));
        assert_eq!(lookup.find_token(port).unwrap(), token, "{}", folder.display());
        let port_files = TokenSource::Lookup(Lookup::port_files_in(&name(), false, env(vars.clone())));
        assert_eq!(port_files.find_token(port).unwrap(), token, "{}", folder.display());
    }
    let e = TokenSource::Lookup(Lookup::port_files_in(&name(), false, env(vars))).find_token(7).unwrap_err();
    let shown = e.to_string();
    assert!(matches!(e, ConnectError::NoToken(_)), "{e:?}");
    assert!(shown.contains(&run.join("localtest").display().to_string()), "{shown}");
}

/// A file in each folder for the same port (one an orphan of an earlier run): the newer one is
/// the live server's.
#[test]
fn with_a_file_in_both_unix_folders_the_newer_one_wins() {
    let tmp = TempDir::new("reach-both");
    let run = tmp.path().join("run");
    let home = tmp.path().join("home");
    let vars: Env = vec![("XDG_RUNTIME_DIR", run.clone().into()), ("HOME", home.clone().into())];
    let folders = [run.join("localtest"), home.join(".cache").join("localtest")];
    for newer in 0..2 {
        let tokens = [test_token(), test_token()];
        for (n, folder) in folders.iter().enumerate() {
            std::fs::create_dir_all(folder).unwrap();
            let path = TokenDir::at(folder).file_for_port(8);
            std::fs::write(&path, tokens[n].as_str()).unwrap();
            let age = if n == newer { Duration::ZERO } else { Duration::from_secs(600) };
            let when = std::time::SystemTime::now() - age;
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(when).unwrap();
        }
        let found = TokenSource::Lookup(Lookup::port_files_in(&name(), false, env(vars.clone()))).find_token(8).unwrap();
        assert_eq!(found, tokens[newer], "the newer file is in {}", folders[newer].display());
    }
}

#[test]
fn the_client_token_flags_are_strict() {
    let token = "a-token-the-user-chose-0123456789";
    let take = |v: &[&str]| ClientTokenFlags::take(v.iter().map(|s| (*s).to_string()).collect());
    let err = |v: &[&str]| take(v).expect_err("refused");
    assert!(err(&["--control-token", token, "--control-token-file", "t"]).contains("either"));
    assert!(err(&["--control-token-file"]).contains("needs a file"));
    assert!(err(&["--control-token-file", "--headless"]).contains("needs a file"));
    assert!(err(&["--control-token-file="]).contains("needs a file"));
    assert!(err(&["--control-token-file=a", "--control-token-file=b"]).contains("twice"));
    let short = err(&["--control-token", "short"]);
    assert!(short.contains("--control-token") && !short.contains("short"), "{short}");

    let (got, rest) = take(&["--connect", "7", "--control-token-file=t", "--", "--control-token-file", "x"]).unwrap();
    assert!(got.chosen());
    assert_eq!(rest, ["--connect", "7", "--", "--control-token-file", "x"]);
    let e = got.refuse_if_chosen("a headless session has no control channel").unwrap_err();
    assert!(e.contains("--connect") && e.contains("headless"), "{e}");

    let (none, rest) = take(&["--headless"]).unwrap();
    assert!(!none.chosen() && none.refuse_if_chosen("x").is_ok());
    assert_eq!(rest, ["--headless"]);
    let (given, _) = take(&["--control-token", token]).unwrap();
    assert!(matches!(given.source(&name()), TokenSource::Fixed(t) if t.as_str() == token));
    let shown = format!("{:?}", take(&["--control-token", token]).unwrap().0);
    assert!(!shown.contains(token), "{shown}");
}

/// N4: the port takes the token from this app's file and closes without answering. That may be
/// this app under load, so it stays an error, but the error names the file and the ways out.
#[test]
fn without_connect_a_port_that_closes_after_the_token_names_the_file_and_the_way_out() {
    let tmp = TempDir::new("reach-closes");
    let (at, _lines) = silent_listener(Duration::ZERO);
    file_for(&tmp, at.port(), &test_token());
    let e = error(reach_app_in(&name(), None, flags(&[]), &at.to_string(), env(user(&tmp, vec![]))));
    let shown = e.to_string();
    let file = user_dir(&tmp).file_for_port(at.port());
    assert!(matches!(e, ConnectError::Busy(_)), "{e:?}");
    assert!(shown.contains(&file.display().to_string()) && shown.contains("--headless") && shown.contains("--connect"), "{shown}");
}

/// N5: an echo of part of the token, or of the token in other letters' case, is not shown either.
#[test]
fn an_excerpt_never_shows_a_part_of_the_token_in_any_case() {
    use super::super::error::excerpt;
    let token = test_token();
    let sent = token.as_str();
    for answer in
        [format!("error: {}", &sent[..40]), format!("ERROR: {}", sent.to_uppercase()), format!("x{}y", &sent[20..28]), sent[56..].to_uppercase()]
    {
        let shown = excerpt(&answer, sent);
        assert!(!shown.to_lowercase().contains(&sent[..8]) && shown.contains("not shown"), "{answer:?} became {shown:?}");
    }
    assert!(excerpt("unknown method `auth`", sent).contains("unknown method"));
}

/// R4: the crate's own answers are shown even when a token chosen by hand shares 8 characters with
/// them (`authentication-secret-1` and "authentication required").
#[test]
fn the_crates_own_answers_are_shown_whatever_the_token() {
    use super::super::error::excerpt;
    use super::super::{BUSY, BUSY_CONNECTIONS, REFUSED};
    for answer in [BUSY, BUSY_CONNECTIONS, REFUSED] {
        for sent in ["authentication-secret-1", "busy: too many connections", "too many control connections!"] {
            assert_eq!(excerpt(answer, sent), format!("{answer:?}"), "{sent}");
        }
    }
    assert!(excerpt("authentication-secret-1 is wrong", "authentication-secret-1").contains("not shown"));
}

/// A program that takes the connection and says nothing holds `mcp --connect` only for the time the
/// caller gives.
#[test]
fn with_connect_a_port_that_never_answers_is_given_up_after_the_callers_time() {
    let (at, first_lines) = silent_listener(Duration::from_secs(3));
    let given = Duration::from_millis(200);
    let started = Instant::now();
    let direct = Remote::connect_authenticated_within(&at.to_string(), TokenSource::Fixed(test_token()), given).unwrap_err();
    let reached = {
        let tmp = TestTokenDir::new("reach-within").unwrap();
        let port = at.port().to_string();
        error(tmp.reach_app_within(&name(), Some(&port), flags(&["--control-token", test_token().as_str()]), "127.0.0.1:1", None, given))
    };
    for e in [direct, reached] {
        assert!(matches!(e, ConnectError::TimedOut(after) if after == given), "{e:?}");
    }
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    for _ in 0..2 {
        first_lines.recv_timeout(Duration::from_secs(2)).expect("both sent their token");
    }
}

/// The time is the first connection's: later ones have the usual 30 s, as when nobody gives one.
#[test]
fn the_callers_time_is_for_the_first_connection_only() {
    let token = test_token();
    let (at, _gate, _outcomes) = serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), token.clone(), AuthLimits::default());
    let source = || TokenSource::Fixed(token.clone());
    let given = Remote::connect_authenticated_within(&at.to_string(), source(), Duration::from_secs(5)).unwrap();
    let usual = Remote::connect_authenticated(&at.to_string(), source()).unwrap();
    assert_eq!((given.handshake_timeout(), usual.handshake_timeout()), (Some(Duration::from_secs(30)), Some(Duration::from_secs(30))));
}
