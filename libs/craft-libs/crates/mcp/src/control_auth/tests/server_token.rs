//! The server's token: where it comes from, and the file it leaves (or not) behind.

use std::ffi::OsString;
use std::net::TcpListener;

use super::super::token_file::loopback_port;
use super::super::{ChannelName, ServerToken, TokenDir};
use super::{TempDir, test_token};

fn env(pairs: Vec<(&'static str, OsString)>) -> impl Fn(&str) -> Option<OsString> {
    move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
}

fn name() -> ChannelName {
    ChannelName::new("localtest").unwrap()
}

#[test]
fn the_file_goes_when_the_server_token_does() {
    let tmp = TempDir::new("drop");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = ServerToken::establish_with(&listener, None, Some(&dir)).unwrap();
    let file = server.file().unwrap().to_path_buf();
    assert!(file.exists());
    drop(server);
    assert!(!file.exists());
}

#[test]
fn a_file_another_instance_rewrote_on_the_same_port_stays() {
    let tmp = TempDir::new("drop-other");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = ServerToken::establish_with(&listener, None, Some(&dir)).unwrap();
    let newer = test_token();
    dir.write_for(&listener, &newer).unwrap();
    drop(server);
    assert_eq!(dir.read_port(listener.local_addr().unwrap().port()).unwrap(), newer);
}

#[test]
fn the_variable_is_the_token_when_no_flag_is_given_and_writes_no_file() {
    let tmp = TempDir::new("env-token");
    let chosen = test_token();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let vars = vec![("LOCALTEST_CONTROL_TOKEN", chosen.as_str().into()), ("USERPROFILE", tmp.path().into()), ("HOME", tmp.path().into())];
    let server = ServerToken::establish_in(&name(), &listener, None, cfg!(windows), env(vars)).unwrap();
    assert_eq!(server.token(), &chosen);
    assert_eq!(server.file(), None);
}

#[test]
fn the_flag_wins_over_the_variable() {
    let flag = test_token();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let vars = vec![("LOCALTEST_CONTROL_TOKEN", test_token().as_str().into())];
    let server = ServerToken::establish_in(&name(), &listener, Some(flag.clone()), cfg!(windows), env(vars)).unwrap();
    assert_eq!(server.token(), &flag);
}

#[test]
fn an_invalid_variable_is_an_error_not_a_generated_token() {
    let tmp = TempDir::new("env-bad");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let vars = vec![("LOCALTEST_CONTROL_TOKEN", "short-secret".into()), ("USERPROFILE", tmp.path().into()), ("HOME", tmp.path().into())];
    let e = ServerToken::establish_in(&name(), &listener, None, cfg!(windows), env(vars)).unwrap_err();
    assert!(e.to_string().contains("LOCALTEST_CONTROL_TOKEN") && !e.to_string().contains("short-secret"), "{e}");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "no file written");
}

#[test]
fn with_nothing_chosen_the_token_is_generated_into_the_user_folder_it_is_given() {
    let tmp = TempDir::new("env-none");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let vars = vec![("USERPROFILE", tmp.path().into()), ("HOME", tmp.path().into()), ("XDG_RUNTIME_DIR", tmp.path().into())];
    let server = ServerToken::establish_in(&name(), &listener, None, cfg!(windows), env(vars.clone())).unwrap();
    let dir = TokenDir::for_user_in(&name(), cfg!(windows), env(vars)).unwrap();
    assert!(dir.path().starts_with(tmp.path()));
    assert_eq!(server.file(), Some(dir.file_for_port(port).as_path()));
    assert_eq!(&dir.read_port(port).unwrap(), server.token());
}

#[test]
fn remove_file_takes_the_file_away_on_an_exit_path_without_a_drop() {
    let tmp = TempDir::new("remove-file");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = ServerToken::establish_with(&listener, None, Some(&dir)).unwrap();
    let file = server.file().unwrap().to_path_buf();
    server.remove_file();
    assert!(!file.exists());
    std::mem::forget(server); // as `std::process::exit` would: no destructor
}

#[test]
fn remove_file_leaves_a_file_another_instance_rewrote() {
    let tmp = TempDir::new("remove-file-other");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = ServerToken::establish_with(&listener, None, Some(&dir)).unwrap();
    let newer = test_token();
    dir.write_for(&listener, &newer).unwrap();
    server.remove_file();
    assert_eq!(dir.read_port(listener.local_addr().unwrap().port()).unwrap(), newer);
}

/// A listener on every interface is not opened here (it may ask the firewall); the address alone
/// goes through the same path.
#[test]
fn a_listener_off_loopback_gets_no_token_chosen_or_generated() {
    let tmp = TempDir::new("off-loopback");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    for at in ["0.0.0.0:7979", "192.0.2.1:7979", "[::]:7979"] {
        let at = at.parse().unwrap();
        assert!(loopback_port(at).is_err());
        assert!(ServerToken::establish_at(at, Some(test_token()), Some(&dir), std::slice::from_ref(&dir)).is_err(), "chosen, {at}");
        assert!(ServerToken::establish_at(at, None, Some(&dir), std::slice::from_ref(&dir)).is_err(), "generated, {at}");
        assert!(dir.write_at(at, &test_token()).is_err(), "write_at, {at}");
    }
    assert!(!dir.path().exists(), "nothing written");
}

/// A file an earlier run left for this port (killed, so its file stayed) holds a token nobody
/// requires any more: a client without a flag would send it and be refused. A chosen token takes it
/// away (the port is this server's now).
#[test]
fn a_chosen_token_removes_the_file_an_earlier_run_left_for_the_port() {
    let tmp = TempDir::new("chosen-orphan");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    dir.write_for(&listener, &test_token()).unwrap();
    let other_port = dir.write_at("127.0.0.1:1".parse().unwrap(), &test_token()).unwrap();

    let server = ServerToken::establish_with(&listener, Some(test_token()), Some(&dir)).unwrap();

    assert_eq!(server.file(), None);
    assert!(!dir.file_for_port(port).exists(), "the orphan of this port stays");
    assert!(other_port.exists(), "another port's file is not this server's");
}

#[test]
fn a_chosen_token_from_the_variable_removes_the_orphan_too() {
    let tmp = TempDir::new("env-orphan");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let vars = vec![("LOCALTEST_CONTROL_TOKEN", test_token().as_str().into()), ("USERPROFILE", tmp.path().into()), ("HOME", tmp.path().into())];
    let dir = TokenDir::for_user_in(&name(), cfg!(windows), env(vars.clone())).unwrap();
    dir.write_for(&listener, &test_token()).unwrap();
    let server = ServerToken::establish_in(&name(), &listener, None, cfg!(windows), env(vars)).unwrap();
    assert_eq!(server.file(), None);
    assert!(!dir.file_for_port(port).exists(), "the orphan stays");
}

/// On Linux the server writes to one of two folders by its own environment; an orphan may sit in
/// either. A chosen token cleans the port's file in both.
#[test]
fn a_chosen_token_cleans_the_orphan_in_both_unix_folders() {
    let tmp = TempDir::new("chosen-both");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let run = tmp.path().join("run");
    let home = tmp.path().join("home");
    let vars = vec![("XDG_RUNTIME_DIR", run.clone().into_os_string()), ("HOME", home.clone().into_os_string())];
    let orphans =
        [run.join("localtest"), home.join(".cache").join("localtest")].map(|d| TokenDir::at(d).write_for(&listener, &test_token()).unwrap());
    let server = ServerToken::establish_in(&name(), &listener, Some(test_token()), false, env(vars)).unwrap();
    assert_eq!(server.file(), None);
    for orphan in orphans {
        assert!(!orphan.exists(), "{} stays", orphan.display());
    }
    assert!(TokenDir::at(&run).path().exists() && port > 0);
}
