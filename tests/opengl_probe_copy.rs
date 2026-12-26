//! The program started as `craft_platform::graphics::Launch` starts it to try the OpenGL driver: a copy with
//! `--probe-opengl-driver` alone on its command line. It has to answer in one line and end, having done nothing
//! else of `main`.
//!
//! No window may ever open here, not even with a `main` that forgets the probe: the program refuses an option it does
//! not know before it opens anything (`cli::parse`), and that is what the copy's would be. The copy
//! also runs under a deadline that ends it.
#![cfg(windows)]

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use craft_mcp::control_auth::testing::TestTokenDir;

/// `craft_platform` doesn't publish the text of its answers, only what every one of them begins with.
const ANSWER: &str = "craft-opengl-probe:";
/// The copy ends by itself in 15 s, with a driver that hangs.
const DEADLINE: Duration = Duration::from_secs(20);

/// The copy, ended whatever becomes of the test.
struct Copy(Child);

impl Drop for Copy {
    fn drop(&mut self) {
        if let Err(why) = self.0.kill().and_then(|()| self.0.wait().map(|_| ())) {
            eprintln!("the copy could not be ended: {why}");
        }
    }
}

#[test]
fn the_copy_that_tries_the_opengl_driver_answers_and_does_nothing_else() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let profile = TestTokenDir::new("opengl-probe").expect("temp folder");
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-player-rs"));
    command.arg("--probe-opengl-driver").env_remove("LOCALPLAYER_CONTROL_TOKEN");
    for variable in ["USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "CRAFT_UPDATE_TEST_DIR"]
    {
        command.env(variable, profile.path());
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    let mut copy = Copy(command.spawn().expect("the program starts"));
    let mut stdout = copy.0.stdout.take().expect("its stdout");
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let mut said = Vec::new();
        let read = stdout.read_to_end(&mut said).map(|_| String::from_utf8_lossy(&said).into_owned());
        // Nobody listens any more when the test already failed for the time.
        let _ = tell.send(read);
    });
    let started = Instant::now();
    while copy.0.try_wait().expect("the copy").is_none() {
        assert!(started.elapsed() < DEADLINE, "the copy did not end in {DEADLINE:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let said = told.recv_timeout(Duration::from_secs(5)).expect("the pipe closes with the copy").expect("the pipe is read");
    assert!(said.lines().any(|line| line.starts_with(ANSWER)), "no answer: {said:?}");
    // The settings, the token's folder and the updater's. (A driver may keep a cache of its own beside them.)
    for name in ["local-player-rs", ".localplayer", "Local Player"] {
        assert!(!profile.path().join(name).exists(), "the copy made {name}");
    }
}
