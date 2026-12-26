//! Where stderr goes, by the table and with the handles a program really gets.

use super::stderr::{is_lost, lost};
use std::{
    fs::File,
    process::{Command, Stdio},
};

#[test]
fn only_a_handle_nobody_can_read_is_lost() {
    for (terminal, character_device, expected, what) in [
        (true, Some(true), false, "a console"),
        (true, Some(false), false, "a terminal over a pipe (mintty)"),
        (false, Some(false), false, "a file or a pipe"),
        (false, Some(true), true, "the null device"),
        (false, None, true, "no handle"),
    ] {
        assert_eq!(lost(terminal, character_device), expected, "{what}");
    }
}

const CHILD: &str = "CRAFT_PLATFORM_STDERR_CHILD";
const CHILD_TEST: &str = "graphics::stderr_tests::say_whether_stderr_is_lost_in_a_child";

/// The child side of [`the_handles_a_program_gets_are_told_apart`].
#[test]
fn say_whether_stderr_is_lost_in_a_child() {
    if std::env::var_os(CHILD).is_some() {
        println!("lost: {}.", is_lost());
    }
}

#[test]
fn the_handles_a_program_gets_are_told_apart() {
    let path = std::env::temp_dir().join(format!("craft-platform-stderr-{}", std::process::id()));
    let file = File::create(&path).expect("a file for the test");
    // Off Windows nothing is asked of the handle.
    for (stderr, lost, what) in [
        (Stdio::null(), cfg!(windows), "the null device, as after an update"),
        (Stdio::piped(), false, "a pipe"),
        (Stdio::from(file), false, "a file"),
    ] {
        let mut child = Command::new(std::env::current_exe().expect("this test binary"));
        child.args(["--exact", CHILD_TEST, "--test-threads=1", "--nocapture"]).env(CHILD, "1");
        let child = child.stdout(Stdio::piped()).stderr(stderr).spawn().expect("the child test runs");
        let stdout = child.wait_with_output().expect("the child's answer").stdout;
        let stdout = String::from_utf8_lossy(&stdout);
        assert!(stdout.contains(&format!("lost: {lost}.")), "{what}:\n{stdout}");
    }
    let _ = std::fs::remove_file(path);
}
