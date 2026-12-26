//! The OpenGL driver tried in a copy of the app: when it is, what each answer does to the starts, and
//! what is learned from a copy that answers, ends or hangs. The copies here are this test program;
//! `tests/opengl_probe.rs` is a whole app with the real driver.

use super::{
    launch::{Build, Failure, configured, start},
    launch_tests::{Blank, GPU, LINUX_BUILD, WARP, WINDOWS, WINDOWS_BUILD, backends_of, graphics_error},
    opengl::{ADAPTER, Answer, FLAG, NO_ADAPTER, is_request, read_answer, say},
    record::Record,
    record_tests::Folder,
    *,
};
use std::{
    cell::Cell,
    ffi::OsString,
    io::{self, Read, Write},
    rc::Rc,
    time::Duration,
};

const X86: Platform = Platform::Windows { dx12_graphics: false };
const DX12: Backends = Backends::DX12;
const GL: Backends = Backends::GL;
const BOTH: Backends = Backends::DX12.union(Backends::GL);
const LOADS: Answer = Answer::Loads { adapter: true };
const ENDED: Answer = Answer::Ended(Some(0xc000_0005_u32.cast_signed()));
const STUCK: Answer = Answer::Stuck(Duration::from_secs(10));

fn unasked() -> Answer {
    Answer::Unasked("no such file".into())
}

struct Run {
    starts: Vec<Backends>,
    /// How many times the driver was tried.
    asked: usize,
    failure: Option<Failure>,
    result: eframe::Result,
    record: String,
}

/// An app on `platform` with `WGPU_BACKEND` as `chosen`, where the DirectX 12 probe `found` that and
/// the copy that tries OpenGL gives `answer`. No start finds graphics, so all there are get made.
fn run(platform: Platform, chosen: Option<Backends>, found: &[Dx12Adapter], answer: Option<Answer>) -> Run {
    let enabled = if platform == Platform::Other { LINUX_BUILD } else { WINDOWS_BUILD };
    run_configured(enabled, answer, |options| configured(options, platform, enabled, chosen, None, |_| found.to_vec()))
}

fn run_configured(enabled: Backends, answer: Option<Answer>, configure: impl FnOnce(&mut NativeOptions) -> launch::Configured) -> Run {
    let asked = Rc::new(Cell::new(0));
    let count = Rc::clone(&asked);
    let try_opengl = answer.map(|answer| {
        Box::new(move || {
            count.set(count.get() + 1);
            answer
        }) as launch::TryOpenGl
    });
    let folder = Folder::new();
    let record = Rc::new(Record::start(Some(folder.file()), "Test App"));
    let mut starts = Vec::new();
    let (result, failure) = start(
        "Test App",
        NativeOptions::default(),
        Box::new(|_| Ok(Box::new(Blank))),
        Build { enabled, try_opengl },
        configure,
        |_, options, _| {
            starts.push(backends_of(&options));
            Err(graphics_error("no luck"))
        },
        &record,
    );
    let record = std::fs::read_to_string(folder.file()).expect("the record");
    Run { starts, asked: asked.get(), failure, result, record }
}

#[test]
fn an_opengl_that_loads_or_is_not_known_changes_no_start() {
    for (platform, found, expected) in
        [(WINDOWS, &[GPU, WARP][..], &[DX12, GL][..]), (WINDOWS, &[WARP], &[BOTH, DX12]), (WINDOWS, &[], &[GL, DX12]), (X86, &[], &[GL])]
    {
        let without = run(platform, None, found, None);
        assert_eq!((without.starts.as_slice(), without.asked), (expected, 0), "{found:?}: an app with no probe");
        assert!(!without.record.contains("OpenGL driver"), "{}", without.record);
        for answer in [LOADS, Answer::Loads { adapter: false }, unasked()] {
            let run = run(platform, None, found, Some(answer.clone()));
            assert_eq!((run.starts.as_slice(), run.asked), (expected, 1), "{platform:?} {found:?} {answer:?}");
            assert_eq!(run.failure, without.failure, "{platform:?} {found:?} {answer:?}");
        }
    }
}

#[test]
fn an_opengl_that_does_not_load_is_in_no_start_and_in_the_list_of_what_was_tried() {
    for (platform, found, expected, tried) in [
        // The first decision had it.
        (WINDOWS, &[WARP][..], &[DX12][..], &[GL, DX12][..]),
        (WINDOWS, &[], &[DX12], &[GL, DX12]),
        // Only the second start wanted it, and there is no other.
        (WINDOWS, &[GPU, WARP], &[DX12], &[DX12, GL]),
        // Nothing else draws in a 32-bit build.
        (X86, &[], &[], &[GL]),
    ] {
        for answer in [ENDED, STUCK, Answer::Ended(None), Answer::Ended(Some(0))] {
            let run = run(platform, None, found, Some(answer.clone()));
            assert_eq!((run.starts.as_slice(), run.asked), (expected, 1), "{platform:?} {found:?} {answer:?}");
            let failure = run.failure.expect("nothing opened");
            assert_eq!(failure.attempts.iter().map(|attempt| attempt.backends).collect::<Vec<_>>(), tried, "{found:?} {answer:?}");
            assert!(!failure.chosen_by_user);
            assert!(matches!(run.result, Err(eframe::Error::Wgpu(_))), "the exit code is a failure: {:?}", run.result);
        }
    }
}

#[test]
fn the_driver_is_not_tried_where_opengl_is_not_the_librarys_choice() {
    for chosen in [GL, BOTH, DX12] {
        let run = run(WINDOWS, Some(chosen), &[WARP], Some(ENDED));
        assert_eq!((run.starts, run.asked), (vec![chosen], 0), "WGPU_BACKEND chose");
    }
    let elsewhere = run(Platform::Other, None, &[], Some(ENDED));
    assert_eq!((elsewhere.starts.len(), elsewhere.asked), (1, 0), "off Windows");
    let own_instance = run_configured(WINDOWS_BUILD, Some(ENDED), |options| {
        set_backends(options, Backends::empty());
        launch::Configured { choice: None, chosen_by_user: false }
    });
    assert_eq!((own_instance.starts.len(), own_instance.asked), (1, 0), "an app with an instance of its own");
}

/// Nearly every computer.
#[test]
fn a_window_that_opens_on_a_gpu_of_directx_12_never_tries_the_driver() {
    let try_opengl: Option<launch::TryOpenGl> = Some(Box::new(|| panic!("the driver was tried")));
    let (result, failure) = start(
        "Test App",
        NativeOptions::default(),
        Box::new(|_| Ok(Box::new(Blank))),
        Build { enabled: WINDOWS_BUILD, try_opengl },
        |options| configured(options, WINDOWS, WINDOWS_BUILD, None, None, |_| vec![GPU, WARP]),
        |_, _, _| Ok(()),
        &Rc::new(Record::start(None, "Test App")),
    );
    assert!(result.is_ok() && failure.is_none());
}

#[test]
fn the_record_has_the_answer_in_one_line_before_the_start_it_decides() {
    for (answer, line) in [
        (LOADS, "it loads ("),
        (Answer::Loads { adapter: false }, "nothing failed, and it has no adapter ("),
        (ENDED, "the copy ended before answering (exit code 0xc0000005); OpenGL is left out ("),
        (Answer::Ended(Some(101)), "the copy ended before answering (exit code 101); OpenGL is left out ("),
        (STUCK, "no answer after 10s, and the copy was ended; OpenGL is left out ("),
        (unasked(), "not known, the copy did not run (no such file); OpenGL stays ("),
    ] {
        let record = run(WINDOWS, None, &[WARP], Some(answer)).record;
        let lines: Vec<_> = record.lines().collect();
        let place = lines.iter().position(|written| written.starts_with(&format!("OpenGL driver, tried in a copy of the app: {line}")));
        let place = place.unwrap_or_else(|| panic!("no {line:?} in {record}"));
        assert!(lines[place].ends_with(" ms)"), "{record}");
        assert!(lines[place + 1].starts_with("Start 1: DirectX 12"), "{record}");
        assert_eq!(record.matches("OpenGL driver").count(), 1, "{record}");
    }
    let record = run(X86, None, &[], Some(ENDED)).record;
    assert!(record.ends_with("\nNo start: nothing is left to draw the window\n"), "{record}");
}

#[test]
fn the_message_says_what_became_of_opengl() {
    for (platform, found, answer, listed) in [
        (
            WINDOWS,
            &[WARP][..],
            ENDED,
            "- OpenGL: the process that tried the OpenGL driver ended before answering (exit code 0xc0000005)\n- DirectX 12: ",
        ),
        (WINDOWS, &[WARP], STUCK, "- OpenGL: the process that tried the OpenGL driver did not answer in 10s\n- DirectX 12: "),
        (
            X86,
            &[],
            ENDED,
            "- OpenGL: the process that tried the OpenGL driver ended before answering (exit code 0xc0000005)\n\nUpdating the video driver",
        ),
    ] {
        let failure = run(platform, None, found, Some(answer)).failure.expect("nothing opened");
        let message = notice::body(&FailureText::default(), "Test App", WINDOWS_BUILD, &failure, None);
        assert!(message.contains(&format!("What was tried:\n{listed}")), "{message}");
        assert!(!message.contains("WGPU_BACKEND"), "nothing is left to choose by hand: {message}");
    }
}

#[test]
fn only_the_argument_alone_is_a_request() {
    let asks = |args: &[&str]| is_request(args.iter().map(OsString::from));
    assert!(asks(&[FLAG]));
    for args in [&[][..], &["--version"], &[FLAG, "a file.txt"], &["a file.txt", FLAG], &[FLAG, FLAG], &["--probe-opengl-driver=1"]] {
        assert!(!asks(args), "{args:?}");
    }
}

/// Keeps each write apart.
#[derive(Default)]
struct Writes(Vec<Vec<u8>>);

impl Write for Writes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.push(bytes.to_vec());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_answer_is_written_in_one_piece() {
    let mut writes = Writes::default();
    say(ADAPTER, &mut writes).expect("nothing fails here");
    assert_eq!(writes.0, [format!("\n{ADAPTER}\n").into_bytes()]);
}

/// The pipe as a driver may leave it, given `at_a_time` bytes for each read.
struct Pipe<'a> {
    left: &'a [u8],
    at_a_time: usize,
}

impl Read for Pipe<'_> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let most = self.at_a_time.min(into.len());
        self.left.read(&mut into[..most])
    }
}

#[test]
fn only_a_whole_line_is_an_answer() {
    let long = "x".repeat(1000);
    for (written, answer) in [
        (format!("\n{ADAPTER}\n"), Some(true)),
        (format!("\n{NO_ADAPTER}\n"), Some(false)),
        (format!("{ADAPTER}\n"), Some(true)),
        (format!("a driver's\noutput{long}\n{ADAPTER}\nand more"), Some(true)),
        (format!("{NO_ADAPTER}\n{ADAPTER}\n"), Some(false)),
        (String::new(), None),
        ("\n\n\n".into(), None),
        // Cut short, or with something around it.
        (ADAPTER.into(), None),
        (format!("{}\n", &ADAPTER[..ADAPTER.len() - 1]), None),
        (format!("{ADAPTER}s\n"), None),
        (format!("{ADAPTER}{long}\n"), None),
        (format!("{long}{ADAPTER}\n"), None),
        (format!(" {ADAPTER}\n"), None),
    ] {
        for at_a_time in [1, 7, 256] {
            assert_eq!(read_answer(Pipe { left: written.as_bytes(), at_a_time }), answer, "{written:?}, {at_a_time} at a time");
        }
    }
    let not_text = [b"\xff\xfe\0\n", ADAPTER.as_bytes(), b"\n"].concat();
    assert_eq!(read_answer(not_text.as_slice()), Some(true));
}

/// Copies that are this test program, told what to do by their environment.
#[cfg(windows)]
mod copies {
    use super::*;
    use crate::graphics::{
        answer_opengl_probe,
        opengl::{GUARD, OpenGlProbe, answer, ask, opengl_has_an_adapter},
    };
    use std::{
        fs::File,
        os::windows::fs::OpenOptionsExt,
        path::{Path, PathBuf},
        process::{Command, exit},
        thread::sleep,
        time::Instant,
    };

    const ROLE: &str = "CRAFT_PLATFORM_TEST_COPY";
    const HELD: &str = "CRAFT_PLATFORM_TEST_COPY_HOLDS";
    /// Of a test that waits for something that does come, on however slow a machine.
    const PLENTY: Duration = Duration::from_secs(60);
    /// How long an ended copy may take to be gone. Less than a minute: that is when the test runner in a copy
    /// says the test is slow, and falls over if the pipe is closed.
    const GONE: Duration = Duration::from_secs(15);
    /// What a copy that hangs waits for. It is ended long before.
    const HANGS: Duration = Duration::from_secs(150);
    const FAULT: i32 = 0xc000_0005_u32.cast_signed();

    fn copy(role: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().expect("this program"));
        command.args(["--exact", "graphics::opengl_tests::copies::a_copy"]).env(ROLE, role);
        command
    }

    /// Writes as a driver would, past the test runner's capture.
    fn write(text: &str) {
        let mut stdout = io::stdout().lock();
        stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()).expect("stdout");
    }

    /// Opens a file that nobody else can open while this process lives.
    fn hold() -> File {
        let path = std::env::var_os(HELD).expect("the file");
        let mut held = File::options().write(true).create_new(true).share_mode(0).open(path).expect("the file");
        held.write_all(b"held").expect("the file");
        held
    }

    /// The file for a copy to [`hold`].
    fn to_hold(folder: &Folder) -> PathBuf {
        let held = folder.file().with_file_name("held");
        std::fs::create_dir_all(held.parent().expect("a folder")).expect("a folder");
        held
    }

    /// Whether the copy that held `path` is gone, or goes soon: ending a process takes the system a moment.
    fn let_go(path: &Path) -> bool {
        let started = Instant::now();
        while started.elapsed() < GONE {
            if std::fs::read(path).is_ok_and(|text| text == b"held") {
                return true;
            }
            sleep(Duration::from_millis(10));
        }
        false
    }

    /// What the copies run; nothing in any other run.
    #[test]
    fn a_copy() {
        let Ok(role) = std::env::var(ROLE) else { return };
        // Nothing here calls `abort`, or faults: Windows would log an error of this program in every run.
        let never = || exit(99);
        match role.as_str() {
            "is the real one" => exit(answer(HANGS, never, opengl_has_an_adapter)),
            "has an adapter" => exit(answer(HANGS, never, || true)),
            "has no adapter" => exit(answer(HANGS, never, || false)),
            "answers after half a line" => {
                write("a driver's own output");
                exit(answer(HANGS, never, || true));
            }
            "answers and faults" => {
                answer(HANGS, never, || true);
                exit(FAULT);
            }
            "answers and hangs" => {
                let _held = hold();
                answer(HANGS, never, || true);
                sleep(HANGS);
            }
            "faults" => exit(FAULT),
            "ends well and says nothing" => exit(0),
            "writes something else" => {
                // More than a pipe holds.
                for _ in 0..20_000 {
                    write("a driver's own output\n");
                }
                write(ADAPTER);
                exit(0);
            }
            "never stops writing" => {
                let _held = hold();
                loop {
                    write("a driver's own output");
                }
            }
            // An app that opened in the place of the copy, and got as far as its own probe.
            "is the app" => {
                let refused = matches!(answer_opengl_probe().ask(), Answer::Unasked(_));
                exit(if refused { 40 } else { 41 });
            }
            "hangs" => {
                let _held = hold();
                sleep(HANGS);
            }
            "is left alone" => exit(answer(
                Duration::from_millis(200),
                || exit(77),
                || {
                    sleep(HANGS);
                    true
                },
            )),
            role => panic!("no such role: {role}"),
        }
    }

    #[test]
    fn what_counts_is_the_answer_and_not_how_the_copy_ends() {
        for (role, expected) in [
            ("has an adapter", LOADS),
            ("has no adapter", Answer::Loads { adapter: false }),
            ("answers after half a line", LOADS),
            ("answers and faults", LOADS),
            ("faults", ENDED),
            ("ends well and says nothing", Answer::Ended(Some(0))),
            ("writes something else", Answer::Ended(Some(0))),
            // A panic.
            ("", Answer::Ended(Some(101))),
        ] {
            assert_eq!(ask(&mut copy(role), PLENTY), expected, "{role:?}");
        }
    }

    /// The answer of a good driver always gets here: the driver of this computer, 150 times. When the exit
    /// code was the answer, a fault while OpenGL was taken down passed for a dead driver 2 times in 100, and
    /// this many runs see that 95 times in 100 (1 - 0.98^150).
    ///
    /// It does not guard the `forget` that leaves OpenGL up: the copy is ended once it answers, so a fault
    /// after that goes unseen here, as it does in the app.
    #[test]
    fn a_good_driver_is_good_every_time() {
        for time in 1..=150 {
            let answer = ask(&mut copy("is the real one"), PLENTY);
            // A build machine may have no OpenGL that wgpu takes.
            assert!(matches!(answer, Answer::Loads { .. }), "time {time}: {answer:?}");
        }
    }

    #[test]
    fn a_copy_that_answered_is_ended_at_once() {
        let folder = Folder::new();
        let held = to_hold(&folder);
        let started = Instant::now();
        assert_eq!(ask(copy("answers and hangs").env(HELD, &held), PLENTY), LOADS);
        assert!(started.elapsed() < PLENTY, "it waited for the copy: {:?}", started.elapsed());
        assert!(let_go(&held), "the copy is still there");
    }

    #[test]
    fn a_copy_that_does_not_answer_is_ended_at_the_deadline() {
        for role in ["hangs", "never stops writing"] {
            let folder = Folder::new();
            let held = to_hold(&folder);
            // A slow machine may not get the copy as far as the file in the first of them.
            let deadline = [3, 15, 60].map(Duration::from_secs).into_iter().find(|&deadline| {
                let started = Instant::now();
                assert_eq!(ask(copy(role).env(HELD, &held), deadline), Answer::Stuck(deadline), "{role:?}");
                let took = started.elapsed();
                assert!(took >= deadline && took < deadline + Duration::from_secs(30), "{role:?}: {took:?}");
                held.exists()
            });
            assert!(deadline.is_some(), "{role:?}: the copy never ran");
            assert!(let_go(&held), "{role:?}: the copy is still there");
        }
    }

    #[test]
    fn a_copy_whose_app_is_gone_ends_by_itself() {
        assert_eq!(ask(&mut copy("is left alone"), PLENTY), Answer::Ended(Some(77)));
    }

    #[test]
    fn a_copy_that_does_not_start_says_nothing_of_the_driver() {
        let answer = ask(&mut Command::new(Path::new("Z:/no such folder/no such program.exe")), PLENTY);
        assert!(matches!(answer, Answer::Unasked(_)), "{answer:?}");
        assert_eq!(answer.refusal(), None);
    }

    #[test]
    fn whatever_opens_in_the_place_of_the_copy_starts_no_other() {
        assert_eq!(ask(&mut copy("is the app"), PLENTY), Answer::Ended(Some(40)));
        assert!(matches!(OpenGlProbe { inside: true }.ask(), Answer::Unasked(_)));
        assert!(std::env::var_os(GUARD).is_none() && !answer_opengl_probe().inside, "this process is no copy");
    }
}
