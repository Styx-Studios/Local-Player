//! The client: where the token comes from and the whole round trip.

use std::ffi::OsString;
use std::net::TcpListener;
use std::path::PathBuf;

use serde_json::json;

use super::super::client::ClientAuth;
use super::super::{AuthLimits, ChannelName, ClientTokenFlags, ConnectError, Lookup, ServerToken, TOKEN_FILE_FLAG, TokenDir, TokenSource};
use super::gate::{serve, serve_on};
use super::{TempDir, test_token};
use crate::remote::{Remote, Target};

fn env(pairs: Vec<(&'static str, OsString)>) -> impl Fn(&str) -> Option<OsString> {
    move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
}

fn name() -> ChannelName {
    ChannelName::new("localtest").unwrap()
}

/// A lookup for `localtest` with the variable set to `value` (or unset), never the process's own.
fn lookup(value: Option<&str>, file: Option<PathBuf>, dir: Option<TokenDir>) -> TokenSource {
    let vars = value.map(|v| vec![("LOCALTEST_CONTROL_TOKEN", OsString::from(v))]).unwrap_or_default();
    TokenSource::Lookup(Lookup::for_app_in(&name(), cfg!(windows), env(vars)).with_file(file).with_dir(dir))
}

#[test]
fn the_named_file_wins_then_the_variable_then_the_file_of_the_port() {
    let tmp = TempDir::new("lookup");
    let dir = TokenDir::at(tmp.path());
    let (named, from_env, by_port) = (test_token(), test_token(), test_token());
    let named_file = tmp.path().join("chosen.token");
    std::fs::write(&named_file, named.as_str()).unwrap();
    std::fs::write(dir.file_for_port(41), by_port.as_str()).unwrap();

    assert_eq!(lookup(Some(from_env.as_str()), Some(named_file), Some(dir.clone())).token_for_port(41).unwrap(), named);
    assert_eq!(lookup(Some(from_env.as_str()), None, Some(dir.clone())).token_for_port(41).unwrap(), from_env);
    assert_eq!(lookup(Some("  "), None, Some(dir.clone())).token_for_port(41).unwrap(), by_port);
    let e = lookup(None, None, Some(dir)).token_for_port(42).unwrap_err();
    assert!(e.contains("LOCALTEST_CONTROL_TOKEN") && e.contains("control-42.token"), "{e}");
}

/// `--control-token-file TOKEN`: the two flags mixed up. A name that could not be a token (too
/// short), and a file that is there, are still named.
#[test]
fn a_token_given_as_the_file_is_not_repeated() {
    let token = test_token();
    let e = lookup(None, Some(PathBuf::from(token.as_str())), None).find_token(7979).unwrap_err();
    assert!(matches!(e, ConnectError::BadToken(_)));
    for said in [e.to_string(), format!("{e:?}")] {
        assert!(!said.contains(token.as_str()), "the error repeats the token");
        assert!(said.contains("--control-token-file") && said.contains("goes in --control-token)"), "{said}");
    }
    // `./TOKEN`: the folder is there, but nobody named one.
    for lead in ["./", "../", ".//./", if cfg!(windows) { r".\" } else { "./" }] {
        let said = lookup(None, Some(PathBuf::from(format!("{lead}{}", token.as_str()))), None).find_token(7979).unwrap_err().to_string();
        assert!(!said.contains(token.as_str()), "{lead} repeats it");
    }
    let short = lookup(None, Some(PathBuf::from("missing.token")), None).find_token(7979).unwrap_err().to_string();
    assert!(short.contains("missing.token"), "{short}");
    let tmp = TempDir::new("client-file-is-there");
    let there = tmp.path().join("a-file-with-a-long-name.token");
    let missing = lookup(None, Some(there.clone()), None).find_token(7979).unwrap_err().to_string();
    assert!(missing.contains("a-file-with-a-long-name.token"), "its folder is there: {missing}");
    std::fs::write(&there, "short").unwrap();
    let said = lookup(None, Some(there), None).find_token(7979).unwrap_err().to_string();
    assert!(said.contains("a-file-with-a-long-name.token"), "{said}");
    // Not in a folder by its name (`x/..` leads where the test cannot change the current folder),
    // but the file is there: it is no token given by mistake.
    std::fs::create_dir(tmp.path().join("x")).unwrap();
    let there = tmp.path().join("x").join("..").join("a-file-with-a-long-name.token");
    let said = lookup(None, Some(there), None).find_token(7979).unwrap_err().to_string();
    assert!(said.contains("a-file-with-a-long-name.token"), "{said}");
}

/// Nor does any `Debug` on the way from the command line to the bridge show it.
#[test]
fn debug_never_shows_what_was_given_as_the_file() {
    let token = test_token();
    let args = || vec![TOKEN_FILE_FLAG.to_string(), token.as_str().to_string()];
    let flags = || ClientTokenFlags::take(args()).unwrap().0;
    let source = flags().source_in(&name(), env(vec![]));
    let remote = Remote::lazy_authenticated("127.0.0.1:1", source.clone());
    let mut shown = vec![format!("{:?}", flags()), format!("{source:?}"), format!("{:#?}", source), format!("{remote:?}")];
    shown.push(format!("{:?}", Target::App(remote)));
    for (at, shown) in shown.iter().enumerate() {
        assert!(!shown.contains(token.as_str()), "number {at} shows it");
        assert!(shown.contains("<given>"), "number {at} does not say that a file was given");
    }
    assert!(format!("{:?}", ClientTokenFlags::default()).contains("file: None"));
}

#[test]
fn a_bad_token_in_the_variable_is_an_error_not_a_fallback() {
    let tmp = TempDir::new("bad-env");
    let dir = TokenDir::at(tmp.path());
    std::fs::write(dir.file_for_port(41), test_token().as_str()).unwrap();
    let e = lookup(Some("short-secret"), None, Some(dir)).token_for_port(41).unwrap_err();
    assert!(e.contains("LOCALTEST_CONTROL_TOKEN") && !e.contains("short-secret"), "{e}");
}

#[test]
fn a_variable_that_is_not_text_is_an_error() {
    #[cfg(windows)]
    let raw = <OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[0xD800, 0x41]);
    #[cfg(unix)]
    let raw = <OsString as std::os::unix::ffi::OsStringExt>::from_vec(vec![0xff, 0x41]);
    let source = TokenSource::Lookup(Lookup::for_app_in(&name(), cfg!(windows), env(vec![("LOCALTEST_CONTROL_TOKEN", raw)])).with_dir(None));
    assert!(source.token_for_port(41).unwrap_err().contains("not valid text"));
}

#[test]
fn debug_never_shows_the_token_of_the_variable() {
    let secret = test_token();
    let source = lookup(Some(secret.as_str()), None, None);
    let auth = ClientAuth { source: source.clone(), handshake_timeout: std::time::Duration::from_secs(1) };
    for shown in [format!("{source:?}"), format!("{auth:?}"), format!("{:?}", TokenSource::Fixed(secret.clone()))] {
        assert!(!shown.contains(secret.as_str()), "{shown}");
    }
}

#[test]
fn for_app_reads_the_variable_and_the_user_folder_it_is_given() {
    let tmp = TempDir::new("for-app");
    let (from_env, by_port) = (test_token(), test_token());
    let profile = tmp.path().to_path_buf();
    let with_env = Lookup::for_app_in(
        &name(),
        cfg!(windows),
        env(vec![("LOCALTEST_CONTROL_TOKEN", from_env.as_str().into()), ("USERPROFILE", profile.clone().into()), ("HOME", profile.clone().into())]),
    );
    assert_eq!(TokenSource::Lookup(with_env).token_for_port(5).unwrap(), from_env);

    let user_dir =
        TokenDir::for_user_in(&name(), cfg!(windows), env(vec![("USERPROFILE", profile.clone().into()), ("HOME", profile.clone().into())])).unwrap();
    std::fs::create_dir_all(user_dir.path()).unwrap();
    std::fs::write(user_dir.file_for_port(5), by_port.as_str()).unwrap();
    let without_env = Lookup::for_app_in(&name(), cfg!(windows), env(vec![("USERPROFILE", profile.clone().into()), ("HOME", profile.into())]));
    assert_eq!(TokenSource::Lookup(without_env).token_for_port(5).unwrap(), by_port);
}

#[test]
fn a_client_finds_the_token_by_the_real_port_and_calls_the_app() {
    let tmp = TempDir::new("e2e");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = ServerToken::establish_with(&listener, None, Some(&dir)).unwrap();
    let (at, _gate, outcomes) = serve_on(listener, server.token().clone(), AuthLimits::default());

    let mut remote = Remote::lazy_authenticated(&at.to_string(), lookup(None, None, Some(dir)));
    assert_eq!(remote.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    assert_eq!(remote.call("doc.save", json!({})).unwrap(), json!("doc.save"));
    assert_eq!(outcomes.try_iter().collect::<Vec<_>>(), vec!["ok"], "one connection, authenticated once");
    drop(server);
}

#[test]
fn a_client_with_the_wrong_token_is_told_so_and_runs_nothing() {
    let (at, _gate, _outcomes) = serve(test_token(), AuthLimits::default());
    let mut remote = Remote::lazy_authenticated(&at.to_string(), TokenSource::Fixed(test_token()));
    let e = remote.call("doc.save", json!({})).unwrap_err();
    assert!(e.contains("refused the control token") && e.contains("nothing was sent"), "{e}");
}

#[test]
fn a_client_with_no_token_to_find_sends_nothing() {
    let tmp = TempDir::new("none");
    let (at, _gate, outcomes) = serve(test_token(), AuthLimits::default());
    let mut remote = Remote::lazy_authenticated(&at.to_string(), lookup(None, None, Some(TokenDir::at(tmp.path()))));
    let e = remote.call("doc.save", json!({})).unwrap_err();
    assert!(e.contains("no control token") && e.contains("nothing was sent"), "{e}");
    assert!(outcomes.try_recv().is_err(), "never connected");
}

/// Set by the test below for the copy of itself it starts with the variable set.
const CHILD: &str = "CRAFT_MCP_CONTROL_AUTH_TEST_CHILD";

/// The process's own environment can only be changed with `unsafe`, so the test runs itself again
/// with `LOCALTEST_CONTROL_TOKEN` set, and the copy checks that `files_only` ignores it.
#[test]
fn files_only_never_reads_the_variable() {
    let from_env = std::env::var("LOCALTEST_CONTROL_TOKEN").ok();
    if std::env::var_os(CHILD).is_some() {
        let tmp = TempDir::new("files-only");
        let dir = TokenDir::at(tmp.path());
        let by_port = test_token();
        std::fs::write(dir.file_for_port(9), by_port.as_str()).unwrap();
        let env_token = from_env.expect("the parent set the variable");
        let read_env = TokenSource::Lookup(Lookup::for_app(&name()).with_dir(Some(dir.clone()))).token_for_port(9).unwrap();
        assert_eq!(read_env.as_str(), env_token, "for_app reads the variable (the copy is set up right)");
        let files_only = TokenSource::Lookup(Lookup::files_only(&name(), Some(dir))).token_for_port(9).unwrap();
        assert_eq!(files_only, by_port);
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args(["--exact", "control_auth::tests::client::files_only_never_reads_the_variable", "--test-threads=1"])
        .env(CHILD, "1")
        .env("LOCALTEST_CONTROL_TOKEN", test_token().as_str())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
}
