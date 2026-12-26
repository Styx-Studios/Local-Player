//! Whether the OpenGL driver of this computer can be loaded, tried in a copy of the app.
//!
//! wgpu loads the driver while it creates an instance that has OpenGL, and a driver that faults there
//! ends the process with no Rust error to handle. The one that goes down is therefore a copy of the app
//! that does nothing else.
//!
//! The copy answers with one line on its stdout, a pipe, as soon as it has listed the adapters, and the
//! app ends it on reading that. How the copy ends means nothing once it answered: taking OpenGL down again
//! may fault with a driver that works (Intel's `ig9icd64.dll`, 1 to 3 times in 100, while wgpu's hidden
//! window and its context are destroyed from two threads).

use super::probe::block_on;
use eframe::wgpu::{Backends, Instance, InstanceDescriptor};
use std::{
    ffi::OsString,
    fmt,
    io::{self, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

/// The only argument of the copy.
pub(super) const FLAG: &str = "--probe-opengl-driver";

/// In the environment of the copy and of whatever is started from it. A process that has it starts no
/// copy: if something between the two (a wrapper around the program) loses the argument, the app that
/// opens in the place of the copy is the last one.
pub(super) const GUARD: &str = "CRAFT_OPENGL_PROBE";

/// How long the copy has to answer. A driver that faults ends it at once, so only one that hangs costs
/// this, and it would hang the app for good. It is long because a cold disk and an antivirus that reads the
/// program and the driver for the first time take seconds, and giving up too early leaves a GPU unused.
const DEADLINE: Duration = Duration::from_secs(10);

/// How long the pipe of a copy that is gone is read for: what it wrote is already there, and a program the
/// driver left behind may keep the pipe open for good.
const LAST_WORDS: Duration = Duration::from_secs(1);

const POLL: Duration = Duration::from_millis(5);

/// The answers of a copy that listed the adapters, each a whole line.
pub(super) const ADAPTER: &str = "craft-opengl-probe: loaded, with an adapter";
pub(super) const NO_ADAPTER: &str = "craft-opengl-probe: loaded, with no adapter";

/// More than any answer: a line this long is none, and the rest of it is not kept.
const LONGEST: usize = 64;

/// Proof that this program answers the OpenGL probe, for [`Launch::probe_opengl`](super::Launch::probe_opengl).
/// Only [`answer_opengl_probe`] makes one, and in the copy that the probe starts it never returns: an app
/// that has this value can't open a second time in the place of the copy.
///
/// ```compile_fail
/// let forged = craft_platform::graphics::OpenGlProbe { inside: false };
/// ```
#[derive(Clone, Debug)]
pub struct OpenGlProbe {
    /// This process descends from a copy.
    pub(super) inside: bool,
}

/// The first line of `main`, before `craft_update::self_update::finish`, the arguments, the
/// single-instance lock and anything else that has an effect:
///
/// ```no_run
/// let opengl = craft_platform::graphics::answer_opengl_probe();
/// // … the rest of `main`, down to the window:
/// let launch = craft_platform::graphics::Launch::new("Local App").probe_opengl(opengl);
/// ```
///
/// In the copy of the app that [`Launch`](super::Launch) starts to try the OpenGL driver, this loads the
/// driver and ends the process. In any other it only looks at the arguments and the environment, and
/// returns what [`Launch::probe_opengl`](super::Launch::probe_opengl) takes. What `main` does before this
/// line, the copy does too: [`main_answers_first`](super::main_answers_first) lets a test refuse it.
///
/// The request is one argument, alone on the command line. Whoever gives it to the app gets a process
/// that lists the OpenGL adapters, with no window to see, prints one line and ends: it reads and writes
/// no file, uses no network and starts nothing. Off Windows the argument means nothing here, and the app refuses it as it
/// does any other it doesn't know.
#[must_use = "without it, `Launch` does not try the OpenGL driver"]
pub fn answer_opengl_probe() -> OpenGlProbe {
    if cfg!(windows) && is_request(std::env::args_os().skip(1)) {
        std::process::exit(answer(DEADLINE + Duration::from_secs(5), || std::process::abort(), opengl_has_an_adapter));
    }
    OpenGlProbe { inside: std::env::var_os(GUARD).is_some() }
}

/// Whether `args`, without the program's name, ask for the probe and nothing else.
pub(super) fn is_request(mut args: impl Iterator<Item = OsString>) -> bool {
    args.next().is_some_and(|first| first == FLAG) && args.next().is_none()
}

/// What the copy does: `try_driver`, and one line with what it found. Returns the exit code, which only
/// tells a person at a prompt whether the line was written.
///
/// The app may be gone (closed by the person) when the driver hangs, so after `limit` the copy ends by
/// itself, with `give_up`. That one is `abort`, and not `exit`, which would wait for a driver stuck while
/// loading. It covers everything but the end itself: `exit` stops the other threads, this watch among
/// them, before the drivers are told, so one that hangs right there with the app already gone stays.
pub(super) fn answer(limit: Duration, give_up: impl FnOnce() + Send + 'static, try_driver: impl FnOnce() -> bool) -> i32 {
    let watch = thread::Builder::new().spawn(move || {
        thread::sleep(limit);
        give_up();
    });
    if let Err(why) = watch {
        log::warn!("graphics: only the app limits the time of its OpenGL probe: {why}");
    }
    let line = if try_driver() { ADAPTER } else { NO_ADAPTER };
    match say(line, &mut io::stdout().lock()) {
        Ok(()) => 0,
        Err(why) => {
            log::warn!("graphics: the OpenGL probe could not answer: {why}");
            1
        }
    }
}

/// Writes `line` on a line of its own, whatever the driver left on the one before, and in one piece: what
/// another thread of the driver writes can't come between its parts.
pub(super) fn say(line: &str, out: &mut impl Write) -> io::Result<()> {
    out.write_all(format!("\n{line}\n").as_bytes())?;
    out.flush()
}

/// Loads the driver, with an instance of OpenGL alone, and lists its adapters.
pub(super) fn opengl_has_an_adapter() -> bool {
    if !Instance::enabled_backend_features().contains(Backends::GL) {
        return false;
    }
    let instance = Instance::new(InstanceDescriptor { backends: Backends::GL, ..InstanceDescriptor::new_without_display_handle() });
    let adapters = block_on(instance.enumerate_adapters(Backends::GL));
    let found = !adapters.is_empty();
    // Never taken down: that is where a good driver may fault, and the process is about to end.
    std::mem::forget((adapters, instance));
    found
}

/// Reads `from` up to the first line that is an answer: whether there is an adapter. `None` when it ends
/// without one. Anything else in it, a driver's own output, is passed over and not kept.
pub(super) fn read_answer(mut from: impl Read) -> Option<bool> {
    let mut line = Vec::with_capacity(LONGEST);
    let mut chunk = [0; 256];
    loop {
        let read = match from.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => read,
            Err(why) if why.kind() == io::ErrorKind::Interrupted => continue,
            Err(why) => {
                log::warn!("graphics: the pipe of the OpenGL probe broke: {why}");
                return None;
            }
        };
        for &byte in chunk.iter().take(read) {
            if byte != b'\n' {
                if line.len() < LONGEST {
                    line.push(byte);
                }
                continue;
            }
            if line == ADAPTER.as_bytes() {
                return Some(true);
            }
            if line == NO_ADAPTER.as_bytes() {
                return Some(false);
            }
            line.clear();
        }
    }
}

/// What became of the copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// It answered; `adapter` is whether OpenGL had one.
    Loads { adapter: bool },
    /// It ended with no answer, with this exit code: the driver faulted, or something else (an antivirus)
    /// ended it.
    Ended(Option<i32>),
    /// It had not answered after this long, and was ended.
    Stuck(Duration),
    /// There was no copy to learn from: nothing is known of the driver.
    Unasked(String),
}

impl Answer {
    /// Why OpenGL can't be in the app's instance, in the words of the message to the person; `None` when it can.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::Loads { .. } | Self::Unasked(_) => None,
            Self::Ended(code) => Some(format!("the process that tried the OpenGL driver ended before answering ({})", exit_code(*code))),
            Self::Stuck(limit) => Some(format!("the process that tried the OpenGL driver did not answer in {limit:?}")),
        }
    }
}

/// For the record.
impl fmt::Display for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loads { adapter: true } => write!(f, "it loads"),
            Self::Loads { adapter: false } => write!(f, "nothing failed, and it has no adapter"),
            Self::Ended(code) => write!(f, "the copy ended before answering ({}); OpenGL is left out", exit_code(*code)),
            Self::Stuck(limit) => write!(f, "no answer after {limit:?}, and the copy was ended; OpenGL is left out"),
            Self::Unasked(why) => write!(f, "not known, the copy did not run ({why}); OpenGL stays"),
        }
    }
}

/// An exception of Windows is known by its hexadecimal code, and any other exit by the decimal one.
fn exit_code(code: Option<i32>) -> String {
    match code {
        Some(code) if code < 0 => format!("exit code {code:#x}"),
        Some(code) => format!("exit code {code}"),
        None => "no exit code".into(),
    }
}

impl OpenGlProbe {
    /// Starts the copy and waits for its answer.
    pub(super) fn ask(&self) -> Answer {
        if self.inside {
            return Answer::Unasked("this process comes from a probe".into());
        }
        match std::env::current_exe() {
            Ok(program) => ask(Command::new(program).arg(FLAG), DEADLINE),
            Err(why) => Answer::Unasked(why.to_string()),
        }
    }
}

/// [`OpenGlProbe::ask`] with the copy's command and its deadline passed in. It returns as soon as there is
/// an answer, and the copy was told to end by then: only one the system itself can't end outlives this.
pub(super) fn ask(command: &mut Command, deadline: Duration) -> Answer {
    command.env(GUARD, "1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    without_console(command);
    let started = Instant::now();
    let mut copy = match command.spawn() {
        Ok(copy) => copy,
        Err(why) => return Answer::Unasked(why.to_string()),
    };
    let Some(stdout) = copy.stdout.take() else {
        end(&mut copy);
        return Answer::Unasked("its stdout is not a pipe".into());
    };
    // A read has no time limit, so it waits in a thread of its own, which nobody waits for: it ends with
    // the answer or with the pipe, which goes when the copy does.
    let (tell, told) = mpsc::channel();
    let reader = thread::Builder::new().spawn(move || {
        if let Some(adapter) = read_answer(stdout)
            && tell.send(adapter).is_err()
        {
            log::info!("graphics: the OpenGL probe answered after the app gave up on it");
        }
    });
    if let Err(why) = reader {
        end(&mut copy);
        return Answer::Unasked(why.to_string());
    }
    loop {
        match told.recv_timeout(POLL) {
            Ok(adapter) => {
                end(&mut copy);
                return Answer::Loads { adapter };
            }
            // The copy closed its stdout: it is ending, or stuck.
            Err(RecvTimeoutError::Disconnected) => thread::sleep(POLL),
            Err(RecvTimeoutError::Timeout) => {}
        }
        match copy.try_wait() {
            // It may have answered right before.
            Ok(Some(status)) => {
                return told.recv_timeout(LAST_WORDS).map_or_else(|_| Answer::Ended(status.code()), |adapter| Answer::Loads { adapter });
            }
            Ok(None) if started.elapsed() < deadline => {}
            Ok(None) => {
                end(&mut copy);
                return Answer::Stuck(deadline);
            }
            Err(why) => {
                end(&mut copy);
                return Answer::Unasked(why.to_string());
            }
        }
    }
}

/// Ends the copy, without waiting for it to be gone.
fn end(copy: &mut Child) {
    if let Err(why) = copy.kill() {
        log::warn!("graphics: the copy that tried OpenGL could not be ended: {why}");
    }
}

/// A debug build is a console program: the copy of one opened with no console would show its own.
fn without_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}
