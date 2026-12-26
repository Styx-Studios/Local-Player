//! `mcp`'s choice of backend, through the suite's `reach_app` over a `TestTokenDir`: a user whose
//! folders are inside a temporary folder (removed when the test ends, also when an assertion
//! fails) and a free port of the test's as the default port. No test reads the user's profile,
//! `LOCALPLAYER_CONTROL_TOKEN` or port 7979.

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use craft_mcp::control_auth::testing::{TestTokenDir, accept_within};
use craft_mcp::control_auth::{AuthLimits, ServerToken, Token};

use super::*;
use crate::automation::control::Control;

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

fn name() -> ChannelName {
    channel_name().expect("the channel name")
}

/// `mcp args`, deciding as a user of `tmp` with `default` as the suite's default address.
fn choose(tmp: &TestTokenDir, default: &str, v: &[&str]) -> Result<Chosen, Failure> {
    backend(&args(v), |name, connect, tokens| tmp.reach_app(name, connect, tokens, default, None))
}

/// The window's channel on a free port, its token generated in `tmp`'s user folder (where an app
/// of that user writes it, and where `mcp` looks).
fn window(tmp: &TestTokenDir) -> Control {
    let limits = AuthLimits { timeout: Duration::from_secs(2), refused_grace: Duration::from_millis(50), ..AuthLimits::default() };
    let dir = tmp.child_tokens(&name());
    Control::start_with(0, limits, |listener| ServerToken::establish_with(listener, None, Some(&dir))).expect("a free port")
}

/// One MCP `command_run` of `playlist.add_folder` on a folder with one media name, through
/// `chosen`, while the window (on a thread of its own here) answers; the command's own JSON and the
/// methods the window ran.
fn add_folder_through(tmp: &TestTokenDir, chosen: Chosen, control: Control) -> (Value, Vec<String>) {
    let media = tmp.path().join("media");
    std::fs::create_dir_all(&media).expect("media folder");
    std::fs::write(media.join("a.mp4"), b"not really media").expect("a media name");
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let window = std::thread::spawn(move || {
        let mut control = control;
        let mut session = Session::new(None);
        let mut calls = vec![];
        let deadline = Instant::now() + Duration::from_secs(10);
        while !flag.load(Ordering::SeqCst) && Instant::now() < deadline {
            control.pump(|method, params| {
                calls.push(method.to_string());
                session.call(method, params)
            });
            std::thread::sleep(Duration::from_millis(2));
        }
        calls
    });
    let add = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "command_run",
        "arguments": {"id": "playlist.add_folder", "params": {"path": media.to_string_lossy()}},
    }});
    let input = format!("{add}\n");
    let mut output = Vec::new();
    let served = craft_mcp::Server::new(Automation::new(chosen.backend)).serve(input.as_bytes(), &mut output);
    done.store(true, Ordering::SeqCst);
    let calls = window.join().expect("the window");
    served.expect("the MCP server");
    let output = String::from_utf8_lossy(&output);
    let reply: Value = serde_json::from_str(output.lines().next().unwrap_or_default()).expect("a reply");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let text = reply["result"]["content"][0]["text"].as_str().unwrap_or_default();
    (serde_json::from_str(text).expect("the command's JSON"), calls)
}

/// A port nothing will ever answer on, and whether anything dialed it.
struct Silent {
    listener: TcpListener,
}

impl Silent {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        listener.set_nonblocking(true).expect("nonblocking");
        Self { listener }
    }

    fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.listener.local_addr().expect("local addr").port())
    }

    fn dialed(&self) -> bool {
        self.listener.accept().is_ok()
    }
}

/// `mcp --connect PORT` end to end, in process: the app's real listener, the bridge finding the
/// generated token in the user's folder by itself, and an MCP `command_run` reaching the window's
/// dispatch.
#[test]
fn connect_reaches_the_real_channel_through_its_token() {
    let tmp = TestTokenDir::new("cli-connect").expect("temp folder");
    let control = window(&tmp);
    let unused = Silent::new();
    let port = control.port().to_string();
    let chosen = choose(&tmp, &unused.addr(), &["--connect", &port]).expect("the app at --connect");
    assert_eq!(chosen.headless_because, None);
    assert_eq!(chosen.backend.describe(), format!("remote 127.0.0.1:{port}"));
    let (added, calls) = add_folder_through(&tmp, chosen, control);
    assert_eq!(added["state"]["count"], 1);
    assert_eq!(calls, ["command.execute"]);
    assert!(!unused.dialed(), "the default port is not touched with --connect");
}

/// Without `--connect`: the app's generated file for the default port, and the app there, is
/// the app.
#[test]
fn without_connect_the_default_port_with_its_file_is_the_app() {
    let tmp = TestTokenDir::new("cli-default").expect("temp folder");
    let control = window(&tmp);
    let default = format!("127.0.0.1:{}", control.port());
    let chosen = choose(&tmp, &default, &[]).expect("the app at the default port");
    assert_eq!(chosen.headless_because, None);
    let (added, calls) = add_folder_through(&tmp, chosen, control);
    assert_eq!(added["state"]["count"], 1);
    assert_eq!(calls, ["command.execute"]);
}

/// Without `--connect` and without the file for the default port: headless, and nothing is dialed.
#[test]
fn without_connect_and_no_file_it_is_headless_without_dialing() {
    let tmp = TestTokenDir::new("cli-nofile").expect("temp folder");
    let default = Silent::new();
    let chosen = choose(&tmp, &default.addr(), &[]).expect("headless");
    let why = chosen.headless_because.expect("a reason");
    assert!(why.contains("no control token file") && why.contains("nothing was dialed"), "{why}");
    assert_eq!(chosen.backend.describe(), Session::new(None).describe());
    assert!(!default.dialed(), "nothing dialed the default port");
}

/// Without `--connect`, the file there but the port held by something that is not this app's
/// channel: headless, naming the file. Two occupants: another program, and a channel whose token
/// is not the file's (the file left by an earlier run).
#[test]
fn without_connect_an_occupant_that_is_not_the_app_is_headless_naming_the_file() {
    let tmp = TestTokenDir::new("cli-occupant").expect("temp folder");
    // Another program: it reads the line and answers something else.
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let default = format!("127.0.0.1:{}", listener.local_addr().expect("local addr").port());
    let file = tmp.child_tokens(&name()).write_for(&listener, &Token::generate().expect("a token")).expect("a token file");
    // Under a deadline: a bridge that never dials fails the test instead of hanging it.
    let other = std::thread::spawn(move || {
        let (stream, _) = accept_within(&listener, Duration::from_secs(10)).expect("the bridge dials the occupant");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).ok();
        std::io::Write::write_all(&mut &stream, b"HTTP/1.1 400 Bad Request\r\n\r\n").ok();
        // Let the client read it before the close.
        std::thread::sleep(Duration::from_millis(300));
    });
    let chosen = choose(&tmp, &default, &[]).expect("headless");
    let why = chosen.headless_because.expect("a reason");
    assert!(why.contains(&file.display().to_string()) && why.contains("did not accept"), "{why}");
    other.join().expect("the other program");

    // A channel of this app with another token: the file is a leftover.
    let tmp = TestTokenDir::new("cli-stale").expect("temp folder");
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("local addr").port();
    let file = tmp.child_tokens(&name()).write_for(&listener, &Token::generate().expect("a token")).expect("a stale file");
    drop(listener);
    let limits = AuthLimits { timeout: Duration::from_secs(2), refused_grace: Duration::from_millis(50), ..AuthLimits::default() };
    // The channel's own token goes elsewhere: the file at the user's folder stays the stale one.
    let elsewhere = tmp.tokens();
    let mut control =
        Control::start_with(port, limits, |listener| ServerToken::establish_with(listener, None, Some(&elsewhere))).expect("the port again");
    let chosen = choose(&tmp, &format!("127.0.0.1:{port}"), &[]).expect("headless");
    let why = chosen.headless_because.expect("a reason");
    assert!(why.contains(&file.display().to_string()) && why.contains("refused"), "{why}");
    let mut calls = 0;
    control.pump(|_, _| {
        calls += 1;
        Ok(Value::Null)
    });
    assert_eq!(calls, 0, "nothing ran");
}

#[test]
fn the_token_flags_of_mcp_are_strict() {
    let tmp = TestTokenDir::new("cli-flags").expect("temp folder");
    let unused = Silent::new();
    // Every case is refused before anything is dialed: `--connect` names the test's own port.
    let port = unused.addr();
    let port = port.rsplit_once(':').map(|(_, p)| p.to_string()).unwrap_or_default();
    let token = "a-token-the-user-chose-0123456789";
    let err = |v: &[&str]| {
        let v: Vec<&str> = v.iter().map(|a| if *a == "PORT" { port.as_str() } else { a }).collect();
        choose(&tmp, &unused.addr(), &v).err().map(|e| e.to_string()).unwrap_or_else(|| panic!("{v:?} must be refused"))
    };
    assert!(err(&["--connect", "PORT", "--control-token", token, "--control-token-file", "t"]).contains("either"));
    assert!(err(&["--headless", "--control-token", token]).contains("--connect"));
    assert!(err(&["--headless", "--control-token-file", "t"]).contains("--connect"));
    assert!(err(&["--control-token", token]).contains("need --connect PORT"));
    assert!(err(&["--connect", "PORT", "--control-token-file"]).contains("needs a file"));
    assert!(err(&["--connect", "PORT", "--control-token-file", "--headless"]).contains("needs a file"));
    assert!(err(&["--connect", "PORT", "--control-token-file=a", "--control-token-file=b"]).contains("twice"));
    let short = err(&["--connect", "PORT", "--control-token", "short"]);
    assert!(short.contains("--control-token") && short.contains("16 bytes") && !short.contains("short"), "{short}");
    for message in [err(&["--headless", "--control-token", token]), err(&["--control-token", token])] {
        assert!(!message.contains(token), "the token is never repeated: {message}");
    }
    assert!(!unused.dialed());
}

/// The hint to start the app is for the one case where nothing listens at the port given; a live
/// app that refuses, is busy, or whose token is nowhere to be found gets no such hint.
#[test]
fn start_the_app_is_said_only_when_nothing_listens() {
    const HINT: &str = "start the app with `local-player-rs --control PORT`";
    let tmp = TestTokenDir::new("cli-hint").expect("temp folder");
    let unused = Silent::new();
    let refused = |v: &[&str]| choose(&tmp, &unused.addr(), v).err().map(|e| e.to_string()).unwrap_or_else(|| panic!("{v:?} must fail"));

    // A port nothing listens on.
    let closed = TcpListener::bind("127.0.0.1:0").expect("a free port").local_addr().expect("local addr").port().to_string();
    let nobody = refused(&["--connect", &closed, "--control-token", "a-token-the-user-chose-0123456789"]);
    assert!(nobody.contains(HINT), "{nobody}");

    // A live channel whose token is in another folder: no token for the client.
    let limits = AuthLimits { timeout: Duration::from_secs(2), refused_grace: Duration::from_millis(50), ..AuthLimits::default() };
    let control = Control::start_with(0, limits, |listener| tmp.establish(listener, None)).expect("a free port");
    let port = control.port().to_string();
    let no_token = refused(&["--connect", &port]);
    assert!(no_token.contains("no control token") && !no_token.contains(HINT), "{no_token}");
    // The wrong token.
    let wrong = refused(&["--connect", &port, "--control-token", "not-the-token-of-this-run-0123456789"]);
    assert!(wrong.contains("refused") && !wrong.contains(HINT), "{wrong}");
    // Busy: every authenticated place taken.
    let file = tmp.tokens().file_for_port(control.port());
    let file = file.to_string_lossy().to_string();
    let held: Vec<craft_mcp::remote::Remote> = (0..limits.max_authenticated)
        .map(|n| {
            craft_mcp::remote::Remote::connect_authenticated(&format!("127.0.0.1:{port}"), TestTokenDir::lookup(&name(), tmp.tokens()))
                .unwrap_or_else(|e| panic!("connection {n}: {e}"))
        })
        .collect();
    let busy = refused(&["--connect", &port, "--control-token-file", &file]);
    assert!(busy.contains("busy") && !busy.contains(HINT), "{busy}");
    drop(held);
    assert!(!unused.dialed());
}

/// An option the commands don't have is refused by its name alone, with exit code 2 and nothing run: what comes with
/// it may be the control token.
#[test]
fn an_unknown_option_is_refused_by_its_name_alone() {
    let token = "a-token-the-user-chose-0123456789";
    let (tmp, unused) = (TestTokenDir::new("cli-unknown").expect("temp folder"), Silent::new());
    let run = |command: &str, line: &[&str]| match command {
        "mcp" => backend(&args(line), |name, connect, tokens| tmp.reach_app(name, connect, tokens, &unused.addr(), None)).err(),
        "run" => batch(&args(line)).err(),
        _ => commands(&args(line)).err(),
    };
    for command in ["mcp", "run", "commands"] {
        let glued = format!("--control-tokn={token}");
        let failure = run(command, &[&glued]).expect("refused");
        assert!(failure.to_string().contains(&format!("unknown {command} option `--control-tokn`")), "{failure}");
        assert_eq!(failure.code(), 2);
        // Not an option, with or without the end of the options before it.
        for line in [&[token][..], &["--", token], &["--", "--headless"], &["--", "--search", "x"], &["--", "--"]] {
            let failure = run(command, line).expect("refused");
            assert!(failure.to_string().contains("takes only options") && !failure.to_string().contains(token), "{failure}");
            assert_eq!(failure.code(), 2);
        }
    }
    for line in
        [&["--cmd", "playback.toggle", "--params", token][..], &["--cmd", "playback.toggle", "--params", "\"a-token-the-user-chose-0123456789\""]]
    {
        let failure = run("run", line).expect("refused");
        assert!(failure.to_string().contains("--params") && !failure.to_string().contains(token), "{failure}");
        assert_eq!(failure.code(), 2);
    }
    // A root flag with no folder of its own.
    for command in ["mcp", "run"] {
        let failure = run(command, &["--automation-read-root", &format!("--control-tokn={token}")]).expect("refused");
        assert!(failure.to_string().contains("--automation-read-root") && !failure.to_string().contains(token), "{failure}");
        assert_eq!(failure.code(), 2);
    }
    // An option in the place of the value that was left out.
    let glued = format!("--control-token={token}");
    for (flag, needs) in [
        ("--cmd", "--cmd needs a command id"),
        ("-c", "--cmd needs a command id"),
        ("--script", "--script needs a file, or - for standard input"),
        ("--commands", "--commands needs a file, or - for standard input"),
    ] {
        for line in [&[flag][..], &[flag, &glued], &[flag, "-t", token], &["--cmd", "app.info", flag, &glued]] {
            assert_eq!(run("run", line), Some(Failure::Usage(needs.into())), "{line:?}");
        }
    }
    assert!(!unused.dialed());
}

/// `--` with nothing after it changes nothing.
#[test]
fn the_end_of_the_options_may_be_said() {
    assert!(commands(&args(&["--search", "nothing has this name", "--"])).is_ok());
    assert!(batch(&args(&["--"])).is_ok());
    let tmp = TestTokenDir::new("cli-end").expect("temp folder");
    let chosen = choose(&tmp, "127.0.0.1:1", &["--headless", "--"]).expect("headless");
    assert!(chosen.headless_because.is_none());
}

/// What runs and fails is another exit code than a line that is wrong.
#[test]
fn a_command_that_fails_is_not_a_wrong_line() {
    let failure = batch(&args(&["--cmd", "playback.toggle", "--"])).expect_err("it needs the window");
    assert!(failure.to_string().contains("step 0 (playback.toggle)"), "{failure}");
    assert_eq!(failure.code(), 1);
}

#[test]
fn an_argument_that_is_not_text_is_told_by_its_place() {
    let name = crate::automation::launch::not_text("a");
    assert_eq!(text(&["--cmd".into(), name]), Err(Failure::Usage("argument 3 is not valid text".into())));
}

/// Only `mcp`, `run` and `commands` are taken here.
#[test]
fn a_file_or_the_channel_is_for_the_window() {
    for line in [&[][..], &["a.mkv"], &["--control", "7979"], &["--nope"], &["--help"], &["--", "--help"], &["--", "mcp"]] {
        assert_eq!(run(&line.iter().map(OsString::from).collect::<Vec<_>>(), None), None, "{line:?}");
    }
}
