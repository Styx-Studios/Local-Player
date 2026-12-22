//! The token file: where it lives, its name, and what it refuses.

use std::ffi::OsString;
use std::net::TcpListener;
use std::path::PathBuf;

use super::super::{ChannelName, ServerToken, Token, TokenDir};
use super::{TempDir, test_token};

fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
    move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(v))
}

#[test]
fn the_user_folder_is_named_after_the_app() {
    let name = ChannelName::new("localsheets").unwrap();
    let win = TokenDir::for_user_in(&name, true, env(&[("USERPROFILE", "C:/Users/u"), ("XDG_RUNTIME_DIR", "/run/user/1")]));
    assert_eq!(win, Some(TokenDir::at(PathBuf::from("C:/Users/u").join(".localsheets"))));
    let run = TokenDir::for_user_in(&name, false, env(&[("XDG_RUNTIME_DIR", "/run/user/1"), ("HOME", "/home/u")]));
    assert_eq!(run, Some(TokenDir::at(PathBuf::from("/run/user/1").join("localsheets"))));
    let home = TokenDir::for_user_in(&name, false, env(&[("XDG_RUNTIME_DIR", ""), ("HOME", "/home/u")]));
    assert_eq!(home, Some(TokenDir::at(PathBuf::from("/home/u").join(".cache").join("localsheets"))));
    assert_eq!(TokenDir::for_user_in(&name, true, env(&[])), None);
}

#[test]
fn a_generated_token_is_filed_under_the_real_port_when_port_0_was_asked() {
    let tmp = TempDir::new("port0");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = ServerToken::establish_with(&listener, None, Some(&dir)).unwrap();

    assert_eq!(server.file(), Some(dir.file_for_port(port).as_path()));
    assert!(!dir.file_for_port(0).exists(), "no control-0.token");
    assert_eq!(&dir.read_port(port).unwrap(), server.token());
}

#[test]
fn a_chosen_token_writes_no_file() {
    let tmp = TempDir::new("chosen");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let chosen = test_token();
    let server = ServerToken::establish_with(&listener, Some(chosen.clone()), Some(&dir)).unwrap();
    assert_eq!(server.token(), &chosen);
    assert_eq!(server.file(), None);
    assert!(!dir.path().exists());
}

#[test]
fn a_generated_token_with_nowhere_to_go_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    assert!(ServerToken::establish_with(&listener, None, None).is_err());
}

#[test]
fn a_leftover_file_is_replaced() {
    let tmp = TempDir::new("leftover");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.file_for_port(port), "old-token-0123456789\n").unwrap();

    let token = test_token();
    dir.write_for(&listener, &token).unwrap();

    assert_eq!(dir.read_port(port).unwrap(), token);
}

#[test]
fn an_empty_or_short_file_is_no_token() {
    let tmp = TempDir::new("short");
    let dir = TokenDir::at(tmp.path());
    std::fs::write(dir.file_for_port(5), "short\n").unwrap();
    assert!(dir.read_port(5).is_err());
    assert!(dir.read_port(6).is_err(), "no file");
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_file_is_0600_in_a_0700_folder_even_over_a_loose_leftover() {
        let tmp = TempDir::new("modes");
        let dir = TokenDir::at(tmp.path().join("localtest"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path = dir.write_for(&listener, &test_token()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = dir.write_for(&listener, &test_token()).unwrap();

        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(dir.path()), 0o700);
    }

    #[test]
    fn a_leftover_that_is_a_link_is_refused_and_its_target_untouched() {
        let tmp = TempDir::new("link-file");
        let dir = TokenDir::at(tmp.path().join("localtest"));
        std::fs::create_dir_all(dir.path()).unwrap();
        let target = tmp.path().join("victim");
        let valid = test_token();
        std::fs::write(&target, valid.as_str()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::os::unix::fs::symlink(&target, dir.file_for_port(port)).unwrap();

        assert!(dir.write_for(&listener, &test_token()).is_err());
        assert!(dir.read_port(port).is_err(), "read followed a link to a valid token");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), valid.as_str());
        assert!(std::fs::symlink_metadata(dir.file_for_port(port)).unwrap().file_type().is_symlink());
    }

    /// A chosen token removes the port's stale file, but never through a link: the channel opens,
    /// and the link is reported, its target untouched.
    #[test]
    fn a_stale_file_that_is_a_link_is_reported_and_left() {
        let tmp = TempDir::new("stale-link");
        let dir = TokenDir::at(tmp.path().join("localtest"));
        std::fs::create_dir_all(dir.path()).unwrap();
        let victim = tmp.path().join("victim");
        std::fs::write(&victim, "keep me").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::os::unix::fs::symlink(&victim, dir.file_for_port(port)).unwrap();

        let server = ServerToken::establish_with(&listener, Some(test_token()), Some(&dir)).unwrap();

        assert_eq!(server.stale_files().len(), 1);
        assert!(server.stale_files()[0].to_string().contains(&dir.file_for_port(port).display().to_string()));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert!(std::fs::symlink_metadata(dir.file_for_port(port)).unwrap().file_type().is_symlink());
    }

    #[test]
    fn a_folder_that_is_a_link_is_refused() {
        let tmp = TempDir::new("link-dir");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
        let linked = tmp.path().join("localtest");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();

        assert!(TokenDir::at(&linked).write_for(&listener, &test_token()).is_err());
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        let port = listener.local_addr().unwrap().port();
        std::fs::write(elsewhere.join(format!("control-{port}.token")), test_token().as_str()).unwrap();
        assert!(TokenDir::at(&linked).read_port(port).is_err(), "read through a linked folder");
        assert_eq!(mode(&elsewhere), 0o755, "the link's target keeps its mode");
    }
}

#[test]
fn the_token_in_a_file_is_parsed_like_any_other() {
    let tmp = TempDir::new("parse");
    let dir = TokenDir::at(tmp.path());
    std::fs::write(dir.file_for_port(9), "  0123456789abcdef \r\n").unwrap();
    assert_eq!(dir.read_port(9).unwrap(), Token::parse("0123456789abcdef").unwrap());
}

#[cfg(windows)]
mod windows {
    use super::*;

    /// A junction needs no privilege (`mklink /J`).
    fn junction(link: &std::path::Path, target: &std::path::Path) {
        let out = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().unwrap();
        assert!(out.status.success(), "mklink /J: {out:?}");
    }

    #[test]
    fn a_folder_that_is_a_junction_is_refused_for_writing_and_reading() {
        let tmp = TempDir::new("junction");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let linked = tmp.path().join("localtest");
        junction(&linked, &elsewhere);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let written = TokenDir::at(&linked).write_for(&listener, &test_token());
        let leaked = std::fs::read_dir(&elsewhere).unwrap().count();
        std::fs::write(elsewhere.join(format!("control-{port}.token")), test_token().as_str()).unwrap();
        let read = TokenDir::at(&linked).read_port(port);
        std::fs::remove_dir(&linked).unwrap();

        assert!(written.is_err(), "junction followed on write");
        assert_eq!(leaked, 0);
        assert!(read.is_err(), "junction followed on read");
    }

    /// A chosen token never removes through a junction: the channel opens, the junction is
    /// reported, and the file behind it stays.
    #[test]
    fn a_stale_folder_that_is_a_junction_is_reported_and_left() {
        let tmp = TempDir::new("stale-junction");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let linked = tmp.path().join("localtest");
        junction(&linked, &elsewhere);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let behind = elsewhere.join(format!("control-{port}.token"));
        std::fs::write(&behind, test_token().as_str()).unwrap();

        let server = ServerToken::establish_with(&listener, Some(test_token()), Some(&TokenDir::at(&linked)));
        let kept = behind.exists();
        std::fs::remove_dir(&linked).unwrap();

        let server = server.unwrap();
        assert_eq!(server.stale_files().len(), 1, "{:?}", server.stale_files());
        assert!(kept, "removed through the junction");
    }

    /// A file symlink needs Developer Mode or the privilege: where it cannot be made, the test
    /// says so and checks nothing more.
    #[test]
    fn a_leftover_that_is_a_file_symlink_is_refused_where_one_can_be_made() {
        let tmp = TempDir::new("symlink-file");
        let dir = TokenDir::at(tmp.path().join("localtest"));
        std::fs::create_dir_all(dir.path()).unwrap();
        let victim = tmp.path().join("victim");
        let valid = test_token();
        std::fs::write(&victim, valid.as_str()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        if let Err(e) = std::os::windows::fs::symlink_file(&victim, dir.file_for_port(port)) {
            eprintln!("no file symlink here ({e}): not checked");
            return;
        }
        assert!(dir.write_for(&listener, &test_token()).is_err());
        assert!(dir.read_port(port).is_err(), "read followed a link to a valid token");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), valid.as_str());
    }
}

#[test]
fn a_token_file_that_is_too_large_or_not_a_file_is_refused() {
    let tmp = TempDir::new("odd-files");
    let dir = TokenDir::at(tmp.path());
    std::fs::write(dir.file_for_port(1), format!("{}{}", test_token().as_str(), " ".repeat(600))).unwrap();
    assert!(dir.read_port(1).is_err(), "too large");
    std::fs::write(dir.file_for_port(3), "é".repeat(400)).unwrap();
    let e = dir.read_port(3).unwrap_err();
    assert!(e.to_string().contains("too large"), "{e}");
    std::fs::create_dir_all(dir.file_for_port(2)).unwrap();
    assert!(dir.read_port(2).is_err(), "a folder");
}

#[test]
fn only_a_loopback_listener_gets_a_token_file() {
    use super::super::token_file::loopback_port;
    assert_eq!(loopback_port("127.0.0.1:7979".parse().unwrap()).unwrap(), 7979);
    assert_eq!(loopback_port("[::1]:7979".parse().unwrap()).unwrap(), 7979);
    for bad in ["0.0.0.0:7979", "192.0.2.1:7979", "[::]:7979", "127.0.0.1:0"] {
        assert!(loopback_port(bad.parse().unwrap()).is_err(), "{bad}");
    }
}

/// The file is written whole or not at all: no temporary file is left beside it, and it holds the
/// token and a newline.
#[test]
fn the_token_file_is_written_whole_and_leaves_no_temporary_file() {
    let tmp = TempDir::new("atomic");
    let dir = TokenDir::at(tmp.path().join("localtest"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let token = test_token();
    let path = dir.write_for(&listener, &token).unwrap();
    let again = test_token();
    dir.write_for(&listener, &again).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{}\n", again.as_str()));
    let names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn a_token_file_that_cannot_be_opened_is_named_in_the_error() {
    let tmp = TempDir::new("named-error");
    let dir = TokenDir::at(tmp.path());
    // A folder where the file should be: not a regular file, and the message says which path.
    std::fs::create_dir_all(dir.file_for_port(12)).unwrap();
    let e = dir.read_port(12).unwrap_err().to_string();
    assert!(e.contains("control-12.token"), "{e}");
}
