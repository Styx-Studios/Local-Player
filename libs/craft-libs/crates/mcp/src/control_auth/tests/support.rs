//! `control_auth::testing`: what an app's tests use to stay off the user's folder and variable.

use std::net::TcpListener;
use std::path::PathBuf;

use serde_json::json;

use super::super::testing::TestTokenDir;
use super::super::{AuthLimits, ChannelName, ClientTokenFlags, ServerToken, TokenDir};
use super::gate::serve_on;
use super::test_token;
use crate::remote::{Remote, Target};

fn name() -> ChannelName {
    ChannelName::new("localtest").unwrap()
}

#[test]
fn a_test_token_dir_serves_a_round_trip_and_goes_when_dropped() {
    let tmp = TestTokenDir::new("round trip").unwrap();
    let root = tmp.path().to_path_buf();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = tmp.establish(&listener, None).unwrap();
    assert!(server.file().is_some_and(|f| f.starts_with(&root)));
    let (at, _gate, _outcomes) = serve_on(listener, server.token().clone(), AuthLimits::default());
    let mut remote = Remote::connect_authenticated(&at.to_string(), TestTokenDir::lookup(&name(), tmp.tokens())).unwrap();
    assert_eq!(remote.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    drop(server);
    drop(tmp);
    assert!(!root.exists());
}

/// Set by the test below for the copy of itself it starts isolated.
const CHILD: &str = "CRAFT_MCP_TESTING_ISOLATE_CHILD";
/// Where the copy must find its user folder.
const EXPECT: &str = "CRAFT_MCP_TESTING_ISOLATE_EXPECT";

/// The test runs itself again through `isolate`, with `LOCALTEST_CONTROL_TOKEN` set first, and the
/// copy checks what an app would see: its user folder inside the test's, and no variable.
#[test]
fn isolate_keeps_a_child_off_the_user_folder_and_the_variable() {
    if std::env::var_os(CHILD).is_some() {
        let expected = PathBuf::from(std::env::var_os(EXPECT).expect("the parent says where"));
        assert_eq!(TokenDir::for_user(&name()), Some(TokenDir::at(expected)));
        assert_eq!(std::env::var_os(name().env_var()), None);
        return;
    }
    let tmp = TestTokenDir::new("isolate").unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "control_auth::tests::support::isolate_keeps_a_child_off_the_user_folder_and_the_variable", "--test-threads=1"])
        .env(name().env_var(), test_token().as_str())
        .env(CHILD, "1")
        .env(EXPECT, tmp.child_tokens(&name()).path());
    let out = tmp.isolate(&mut command, &name()).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
    assert!(tmp.child_tokens(&name()).path().starts_with(tmp.path()));
}

/// An app's own test of `mcp` without `--connect`: the server writes where the test's user keeps
/// it, the default port is the test's, and nothing real is read.
#[test]
fn reach_app_in_a_test_token_dir_reaches_the_test_server() {
    let tmp = TestTokenDir::new("reach").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = ServerToken::establish_with(&listener, None, Some(&tmp.child_tokens(&name()))).unwrap();
    let (at, _gate, _outcomes) = serve_on(listener, server.token().clone(), AuthLimits::default());
    let Ok(Target::App(mut remote)) =
        tmp.reach_app(&name(), None, ClientTokenFlags::default(), &at.to_string(), Some("a-variable-that-is-never-sent-0123"))
    else {
        panic!("the test server, through its file")
    };
    assert_eq!(remote.call("doc.inspect", json!({})).unwrap(), json!("doc.inspect"));
    let none = tmp.reach_app(&name(), None, ClientTokenFlags::default(), "127.0.0.1:1", None);
    assert!(matches!(none, Ok(Target::Headless { .. })), "{none:?}");
}
