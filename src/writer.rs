//! Saving on a thread of its own, for what is saved while the video plays: the flush of a slow disk must not be a frame
//! that comes late.
//!
//! There is one thread and one place in the line: what is asked for while a save runs waits for it, and takes the place
//! of what was waiting. [`Writer::overtake`] comes before a save of the same file on the caller's thread, so that the
//! older one never lands on top of it: what waits is dropped, and what runs is waited for a little. One that takes
//! longer than that finds out by its [`Turn`], which it asks once it has the file to itself.

use std::io::{Error, Result};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

type Save<J, R> = dyn Fn(&J, &Turn) -> Result<R> + Send + Sync;

/// A save that ended: what it was given, and what came of it.
pub type Done<J, R> = (J, Result<R>);

/// Whether a save of the thread still counts.
pub struct Turn {
    number: u64,
    overtaken: Arc<AtomicU64>,
}

impl Turn {
    /// The caller has saved since, or is about to.
    pub fn is_over(&self) -> bool {
        self.overtaken.load(Ordering::SeqCst) >= self.number
    }
}

pub struct Writer<J, R> {
    shared: Arc<Shared<J, R>>,
    save: Arc<Save<J, R>>,
    /// Started by the first save, and again if it is ever gone.
    thread: Option<JoinHandle<()>>,
    /// The number of the last save asked for.
    last: u64,
    /// The saves up to this one don't count any more.
    overtaken: Arc<AtomicU64>,
}

struct Shared<J, R> {
    line: Mutex<Line<J, R>>,
    changed: Condvar,
}

struct Line<J, R> {
    next: Option<(J, Turn)>,
    running: bool,
    done: Option<Done<J, R>>,
    /// The writer is gone, and the thread goes too.
    closed: bool,
}

impl<J, R> Shared<J, R> {
    fn line(&self) -> MutexGuard<'_, Line<J, R>> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<J: Send + 'static, R: Send + 'static> Writer<J, R> {
    /// `save` runs on the thread, and must ask its [`Turn`] with the file locked, before it writes.
    pub fn new(save: impl Fn(&J, &Turn) -> Result<R> + Send + Sync + 'static) -> Self {
        let line = Line { next: None, running: false, done: None, closed: false };
        Self {
            shared: Arc::new(Shared { line: Mutex::new(line), changed: Condvar::new() }),
            save: Arc::new(save),
            thread: None,
            last: 0,
            overtaken: Arc::default(),
        }
    }

    /// Saves `job` on the thread, in the place of the one that waits, if any.
    pub fn ask(&mut self, job: J) -> Result<()> {
        if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            self.shared.line().running = false;
            let (shared, save) = (self.shared.clone(), self.save.clone());
            self.thread = Some(Builder::new().name("position-writer".into()).spawn(move || run(&shared, &*save))?);
        }
        self.last += 1;
        self.shared.line().next = Some((job, Turn { number: self.last, overtaken: self.overtaken.clone() }));
        self.shared.changed.notify_all();
        Ok(())
    }

    /// The last save that ended since the last call.
    pub fn done(&self) -> Option<Done<J, R>> {
        self.shared.line().done.take()
    }

    /// Whether a save was asked for and [`Self::done`] has not told of it yet.
    pub fn is_busy(&self) -> bool {
        let line = self.shared.line();
        line.next.is_some() || line.running || line.done.is_some()
    }

    /// From here on what the thread was asked for doesn't count, nor what came of it. Waits `limit` at most for the one
    /// that runs.
    pub fn overtake(&self, limit: Duration) {
        self.overtaken.store(self.last, Ordering::SeqCst);
        let started = Instant::now();
        let mut line = self.shared.line();
        line.next = None;
        while line.running
            && self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
            && let Some(left) = limit.checked_sub(started.elapsed())
        {
            line = self.shared.changed.wait_timeout(line, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        line.done = None;
    }
}

impl<J, R> Drop for Writer<J, R> {
    /// Nobody waits for the thread here: a disk that doesn't answer must not hold the window.
    fn drop(&mut self) {
        self.shared.line().closed = true;
        self.shared.changed.notify_all();
    }
}

fn run<J, R>(shared: &Shared<J, R>, save: &Save<J, R>) {
    let mut line = shared.line();
    while !line.closed {
        let Some((job, turn)) = line.next.take() else {
            line = shared.changed.wait(line).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        line.running = true;
        drop(line);
        let saved = catch_unwind(AssertUnwindSafe(|| save(&job, &turn))).unwrap_or_else(|_| Err(Error::other("the save panicked")));
        line = shared.line();
        line.running = false;
        if !turn.is_over() {
            line.done = Some((job, saved));
        }
        shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};

    const LONG: Duration = Duration::from_secs(20);

    /// A writer whose saves say that they began, and end when they are told to.
    fn slow() -> (Writer<u32, u32>, Receiver<u32>, Sender<()>) {
        let (began, begins) = channel();
        let (go, gate) = channel::<()>();
        let gate = Mutex::new(gate);
        let writer = Writer::new(move |job: &u32, _: &Turn| {
            began.send(*job).map_err(Error::other)?;
            gate.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(LONG).map_err(Error::other)?;
            Ok(*job)
        });
        (writer, begins, go)
    }

    fn wait_for<J: Send + 'static, R: Send + 'static>(writer: &Writer<J, R>) -> Done<J, R> {
        let started = Instant::now();
        loop {
            if let Some(done) = writer.done() {
                return done;
            }
            assert!(started.elapsed() < LONG, "the save never ended");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn only_the_last_one_asked_for_waits() {
        let (mut writer, begins, go) = slow();
        writer.ask(1).unwrap();
        assert_eq!(begins.recv_timeout(LONG), Ok(1));
        for job in 2..=5 {
            writer.ask(job).unwrap();
        }
        go.send(()).unwrap();
        assert_eq!(begins.recv_timeout(LONG), Ok(5));
        go.send(()).unwrap();
        while wait_for(&writer).0 != 5 {}
        assert!(!writer.is_busy());
        assert!(begins.try_recv().is_err(), "one that was replaced ran");
    }

    /// The caller saves by itself: what waited never runs, what runs is waited for, and nothing is told of either.
    #[test]
    fn overtaking_waits_for_the_one_that_runs_and_drops_the_other() {
        let (mut writer, begins, go) = slow();
        writer.ask(1).unwrap();
        begins.recv_timeout(LONG).unwrap();
        writer.ask(2).unwrap();
        let ending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            go.send(()).unwrap();
            go
        });
        let started = Instant::now();
        writer.overtake(LONG);
        assert!(started.elapsed() >= Duration::from_millis(90) && started.elapsed() < LONG, "{:?}", started.elapsed());
        assert!(!writer.is_busy() && writer.done().is_none());
        let go = ending.join().unwrap();
        writer.ask(3).unwrap();
        assert_eq!(begins.recv_timeout(LONG), Ok(3), "the next save after it runs");
        go.send(()).unwrap();
        assert!(matches!(wait_for(&writer), (3, Ok(3))));
    }

    /// A disk that doesn't answer: the caller goes on, the writer goes away, and the save knows that it is late.
    #[test]
    fn a_save_that_never_ends_holds_nobody() {
        let (told, turn) = channel();
        let (began, begins) = channel();
        let (go, gate) = channel::<()>();
        let gate = Mutex::new(gate);
        let mut writer = Writer::new(move |(): &(), turn: &Turn| {
            began.send(turn.is_over()).map_err(Error::other)?;
            gate.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(LONG).map_err(Error::other)?;
            told.send(turn.is_over()).map_err(Error::other)
        });
        writer.ask(()).unwrap();
        assert_eq!(begins.recv_timeout(LONG), Ok(false));
        let started = Instant::now();
        writer.overtake(Duration::from_millis(50));
        drop(writer);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        go.send(()).unwrap();
        assert_eq!(turn.recv_timeout(LONG), Ok(true));
    }

    /// A panic is an error like any other, told once, and the next save runs.
    #[test]
    fn a_panic_is_an_error_and_the_next_save_runs() {
        let mut writer = Writer::new(|job: &u32, _: &Turn| if *job == 1 { panic!("a test") } else { Ok(*job) });
        writer.ask(1).unwrap();
        assert_eq!(wait_for(&writer).1.unwrap_err().to_string(), "the save panicked");
        writer.ask(2).unwrap();
        assert!(matches!(wait_for(&writer), (2, Ok(2))));
        writer.ask(1).unwrap();
        writer.overtake(LONG);
        assert!(!writer.is_busy());
    }

    /// Even a thread that is gone altogether is replaced, and nobody waits for it.
    #[test]
    fn a_thread_that_is_gone_is_replaced() {
        let mut writer = Writer::new(|job: &u32, _: &Turn| Ok(*job));
        let gone = std::thread::spawn(|| {});
        while !gone.is_finished() {
            std::thread::yield_now();
        }
        writer.thread = Some(gone);
        writer.shared.line().running = true;
        let started = Instant::now();
        writer.overtake(LONG);
        assert!(started.elapsed() < Duration::from_secs(5));
        writer.ask(7).unwrap();
        assert!(matches!(wait_for(&writer), (7, Ok(7))));
    }
}
