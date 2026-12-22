//! The token variable handed over by the app (read and removed from its environment at the start
//! of `main`) behaves exactly as the variable read from the environment: one implementation, the
//! environment's value given or the app's.

use std::ffi::OsString;
use std::net::TcpListener;

use super::super::{AuthLimits, ChannelName, ClientTokenFlags, ConnectError, ServerToken, with_variable};
use super::gate::serve_on;
use super::{TempDir, test_token};
use crate::remote::{Target, reach_app_in};

fn name() -> ChannelName {
    ChannelName::new("localtest").unwrap()
}

type Env = Vec<(String, OsString)>;

fn env(pairs: Env) -> impl Fn(&str) -> Option<OsString> {
    move |name: &str| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

/// A user whose profile is `tmp`, with the app's variable set to `variable` if given.
fn user(tmp: &TempDir, variable: Option<&str>) -> Env {
    let mut vars: Env = vec![("USERPROFILE".into(), tmp.path().into()), ("HOME".into(), tmp.path().into())];
    vars.extend(variable.map(|v| (name().env_var(), v.into())));
    vars
}

fn flags(args: &[&str]) -> ClientTokenFlags {
    ClientTokenFlags::take(args.iter().map(|s| (*s).to_string()).collect()).unwrap().0
}

/// What a caller sees of an outcome: the variant and its words (an app session by its address).
fn seen(target: Result<Target, ConnectError>) -> String {
    match target {
        Ok(Target::App(remote)) => format!("app at {}", remote.addr()),
        Ok(Target::Headless { why }) => format!("headless: {why}"),
        Err(e) => format!("error {:?}: {e}", e.kind()),
    }
}

/// The values a variable may hold: unset, blank, invalid, another valid token, the app's own.
fn values(app_token: &str) -> Vec<Option<String>> {
    vec![None, Some("   ".into()), Some("short".into()), Some(test_token().as_str().into()), Some(app_token.into())]
}

#[test]
fn the_client_with_the_value_given_does_what_it_does_with_the_variable_set() {
    let token = test_token();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, _gate, _seen) = serve_on(listener, token.clone(), AuthLimits::default());
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let port = at.port().to_string();
    for value in values(token.as_str()) {
        for (connect, default_addr) in [(Some(port.as_str()), "127.0.0.1:1"), (None, nobody.as_str())] {
            let tmp = TempDir::new("variable-client");
            let from_env = seen(reach_app_in(&name(), connect, flags(&[]), default_addr, env(user(&tmp, value.as_deref()))));
            let given = seen(reach_app_in(
                &name(),
                connect,
                flags(&[]),
                default_addr,
                with_variable(&name(), value.as_ref().map(OsString::from), env(user(&tmp, None))),
            ));
            let case = format!("connect {connect:?}, variable {}", if value.is_some() { "set" } else { "unset" });
            assert_eq!(given, from_env, "{case}");
        }
    }
}

/// The app took the variable out of its environment and hands over nothing: a variable still in
/// the environment (a copy left by mistake) is not read.
#[test]
fn the_client_with_no_value_given_does_not_read_the_environment() {
    let token = test_token();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, _gate, _seen) = serve_on(listener, token.clone(), AuthLimits::default());
    let tmp = TempDir::new("variable-none");
    let port = at.port().to_string();
    let given =
        seen(reach_app_in(&name(), Some(&port), flags(&[]), "127.0.0.1:1", with_variable(&name(), None, env(user(&tmp, Some(token.as_str()))))));
    let unset = seen(reach_app_in(&name(), Some(&port), flags(&[]), "127.0.0.1:1", env(user(&tmp, None))));
    assert_eq!(given, unset);
    assert!(given.starts_with("error"), "{given}");
}

#[test]
fn the_server_with_the_value_given_does_what_it_does_with_the_variable_set() {
    for value in values(test_token().as_str()) {
        let (tmp_env, tmp_given) = (TempDir::new("variable-server-env"), TempDir::new("variable-server-given"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let outcome = |s: std::io::Result<ServerToken>| match s {
            Ok(s) => Ok((s.token().clone(), s.file().is_some())),
            Err(e) => Err(format!("{:?}: {e}", e.kind())),
        };
        let from_env = outcome(ServerToken::establish_in(&name(), &listener, None, cfg!(windows), env(user(&tmp_env, value.as_deref()))));
        let given = outcome(ServerToken::establish_in(
            &name(),
            &listener,
            None,
            cfg!(windows),
            with_variable(&name(), value.as_ref().map(OsString::from), env(user(&tmp_given, None))),
        ));
        match (&from_env, &given) {
            // A generated token differs run to run: both generated, both written.
            (Ok((_, true)), Ok((_, true))) => {}
            _ => assert_eq!(given, from_env, "variable {}", if value.is_some() { "set" } else { "unset" }),
        }
    }
}

#[test]
fn a_variables_value_is_parsed_as_the_environment_is() {
    let name = name();
    let var = name.env_var();
    assert_eq!(name.token_from_variable(None), Ok(None));
    assert_eq!(name.token_from_variable(Some(" \t ".into())), Ok(None));
    let short = name.token_from_variable(Some("short".into())).unwrap_err();
    assert!(short.starts_with(&var) && !short.contains("short\""), "{short}");
    let token = test_token();
    assert_eq!(name.token_from_variable(Some(format!(" {} ", token.as_str()).into())), Ok(Some(token)));
}
