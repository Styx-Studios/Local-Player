//! One call to the app, which its caller may give up, and what is known of it when it ends without
//! a result.
//!
//! The app cannot be told to stop what it runs, so giving a call up only ends the wait. The app
//! still owes that call's reply: the bridge keeps the connection and remembers the reply, and the
//! next call reads it and drops it before it is sent, so calls stay in order and none gets the
//! reply of another. While it waits for that, the next call is in the queue: nothing of it has
//! gone out, and it can be given up without a trace.

use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{MAX_REPLY_BYTES, REPLY_TIMEOUT, Remote};
use crate::control_auth::ControlStream;
use crate::jsonrpc::read_line_capped;

/// How often a call that can be given up asks its caller.
const POLL: Duration = Duration::from_millis(100);
/// The longest single wait asked of the system, which has no room for any [`Duration`]; a longer
/// limit takes several.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
/// The pause between attempts to write to a connection whose buffers are full.
const WRITE_PAUSE: Duration = Duration::from_millis(5);

/// Why a call ended without a result, by what the app may have done with it. The text (`Display`)
/// is the message [`Remote::call`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The app ran nothing of it, and never will: it was not sent (the app is not reachable, or
    /// the caller gave it up in the queue), or the app refused the line.
    NothingRan { given_up: bool, why: String },
    /// It went out, at least in part, and no answer came: the app may have run it, or may still.
    /// Look at the app's state before trying again; the bridge never sends it twice.
    MayHaveRun { given_up: bool, why: String },
    /// The app ran it and answered with this error.
    Answered(String),
}

impl CallError {
    /// The caller gave the call up, as opposed to a failure.
    pub fn given_up(&self) -> bool {
        matches!(self, Self::NothingRan { given_up: true, .. } | Self::MayHaveRun { given_up: true, .. })
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingRan { why, .. } | Self::MayHaveRun { why, .. } | Self::Answered(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for CallError {}

/// Whether the caller still waits: forever, or until its callback says otherwise (once it did, it
/// is not asked again).
pub(crate) struct Patience<'a> {
    cancelled: Option<&'a mut dyn FnMut() -> bool>,
    /// What the caller last said.
    pub(crate) gave_up: bool,
}

impl<'a> Patience<'a> {
    /// A caller that cannot give up.
    pub(crate) fn endless() -> Self {
        Self { cancelled: None, gave_up: false }
    }

    pub(crate) fn until(cancelled: &'a mut dyn FnMut() -> bool) -> Self {
        Self { cancelled: Some(cancelled), gave_up: false }
    }

    /// Ask the caller.
    pub(crate) fn over(&mut self) -> bool {
        if !self.gave_up
            && let Some(cancelled) = &mut self.cancelled
        {
            self.gave_up = cancelled();
        }
        self.gave_up
    }

    /// How long one wait may last before the caller is asked again, with `left` at most.
    pub(crate) fn slice(&self, left: Duration) -> Duration {
        if self.cancelled.is_some() { left.min(POLL) } else { left }
    }

    fn can_end(&self) -> bool {
        self.cancelled.is_some()
    }
}

/// The error of a wait its caller gave up; [`Patience`] is what tells it from a failure.
fn gave_up() -> std::io::Error {
    std::io::Error::other("given up by the caller")
}

/// The connection's reader, asking the caller while nothing arrives.
struct Asking<'a, 'b> {
    reader: &'a mut BufReader<ControlStream>,
    patience: &'a mut Patience<'b>,
}

impl BufRead for Asking<'_, '_> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.patience.can_end() && self.reader.buffer().is_empty() {
            wait_for_bytes(self.reader.get_ref(), REPLY_TIMEOUT, self.patience)?;
        }
        self.reader.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        self.reader.consume(n);
    }
}

impl Read for Asking<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

/// The read timeout to put back on a socket whose own was shortened: at [`ReadTimeout::restore`],
/// or when dropped before it (the caller's callback panicked).
struct ReadTimeout<'a> {
    stream: &'a TcpStream,
    after: Option<Duration>,
}

impl ReadTimeout<'_> {
    fn restore(mut self) -> std::io::Result<()> {
        self.after.take().map_or(Ok(()), |after| self.stream.set_read_timeout(Some(after)))
    }
}

impl Drop for ReadTimeout<'_> {
    fn drop(&mut self) {
        if let Some(after) = self.after.take() {
            // Unwinding: there is nobody to tell.
            let _ = self.stream.set_read_timeout(Some(after));
        }
    }
}

/// Wait until `stream` has something to read (or its end), for `limit` at most, asking the caller
/// while nothing comes. It only peeks: a wait that runs out never takes a byte. Afterwards `limit`
/// is the stream's read timeout.
pub(crate) fn wait_for_bytes(stream: &TcpStream, limit: Duration, patience: &mut Patience) -> std::io::Result<()> {
    let started = Instant::now();
    let timeout = ReadTimeout { stream, after: Some(limit.min(LONGEST_WAIT)) };
    let outcome = loop {
        let left = limit.saturating_sub(started.elapsed());
        if left.is_zero() {
            break Err(ErrorKind::TimedOut.into());
        }
        if let Err(e) = stream.set_read_timeout(Some(patience.slice(left).min(LONGEST_WAIT))) {
            break Err(e);
        }
        match stream.peek(&mut [0]) {
            Ok(_) => break Ok(()),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if patience.over() {
                    break Err(gave_up());
                }
            }
            Err(e) => break Err(e),
        }
    };
    timeout.restore()?;
    outcome
}

/// Write `line`, asking the caller while the app takes nothing. The error comes with whether any of
/// it went out.
pub(super) fn send(stream: &mut ControlStream, line: &[u8], patience: &mut Patience) -> Result<(), (std::io::Error, bool)> {
    if !patience.can_end() {
        // How much of it went out is not known.
        return stream.write_all(line).map_err(|e| (e, true));
    }
    stream.set_nonblocking(true).map_err(|e| (e, false))?;
    write_while(stream, line, patience)?;
    stream.set_nonblocking(false).map_err(|e| (e, true))
}

/// The loop of [`send`], on a writer that does not block.
pub(super) fn write_while(out: &mut impl Write, line: &[u8], patience: &mut Patience) -> Result<(), (std::io::Error, bool)> {
    let mut sent = 0;
    while sent < line.len() {
        let failed = match out.write(&line[sent..]) {
            Ok(0) => ErrorKind::WriteZero.into(),
            Ok(n) => {
                sent += n;
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if !patience.over() {
                    std::thread::sleep(WRITE_PAUSE);
                    continue;
                }
                gave_up()
            }
            Err(e) => e,
        };
        return Err((failed, sent > 0));
    }
    Ok(())
}

impl Remote {
    /// Call one control method. `Ok` carries the `result`, `Err` the error message (with whether the
    /// operation may have completed, when the connection failed mid-call).
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.run(method, params, &mut Patience::endless()).map_err(|e| e.to_string())
    }

    /// [`Remote::call`], which the caller can give up: `cancelled` is asked on this thread, before
    /// anything is sent and then about every 100 ms while the app neither takes nor sends a byte,
    /// and once it says true the call returns. The error tells what is known of the call
    /// ([`CallError`]): given up in the queue ([`CallError::NothingRan`]: nothing was sent, nor will
    /// be), or after it was sent ([`CallError::MayHaveRun`]: the app cannot be stopped from here).
    ///
    /// The queue is the wait for the reply the app still owes to a call given up before: this one is
    /// sent only after that reply came (or its connection ended, or 90 s went by), as it would be
    /// by a caller that had waited. Nothing is ever sent twice.
    ///
    /// Only the attempt to connect (800 ms for each address) is not interrupted.
    pub fn call_cancellable(&mut self, method: &str, params: Value, mut cancelled: impl FnMut() -> bool) -> Result<Value, CallError> {
        self.run(method, params, &mut Patience::until(&mut cancelled))
    }

    fn run(&mut self, method: &str, params: Value, patience: &mut Patience) -> Result<Value, CallError> {
        if self.mid_call {
            // The callback panicked under the last call: part of its line, or its reply, may be left
            // on the connection.
            self.conn = None;
            self.owed = false;
        }
        self.mid_call = true;
        let outcome = self.attempt(method, params, patience);
        self.mid_call = false;
        outcome
    }

    fn attempt(&mut self, method: &str, params: Value, patience: &mut Patience) -> Result<Value, CallError> {
        let queued = self.owed;
        if patience.over() || !self.settle(patience) {
            let when = if queued { "while it waited for an earlier call" } else { "before it was sent" };
            return Err(self.unsent(method, when));
        }
        if let Err(e) = self.prepare_connection(patience) {
            self.conn = None;
            if patience.gave_up {
                return Err(self.unsent(method, "before it was sent"));
            }
            let why = format!("the app at {} is not reachable: {e}; `{method}`: nothing was sent", self.addr);
            return Err(CallError::NothingRan { given_up: false, why });
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut line = json!({"id": id, "method": method, "params": params}).to_string();
        line.push('\n');
        let Some((_, writer)) = self.conn.as_mut() else {
            // Never: it was just prepared.
            return Err(CallError::NothingRan { given_up: false, why: format!("not connected to the app at {}: nothing was sent", self.addr) });
        };
        if let Err((e, went_out)) = send(writer, line.as_bytes(), patience) {
            self.conn = None;
            return Err(self.cut_short(method, &e, went_out, patience.gave_up));
        }
        let mut buf = Vec::new();
        let v: Value = match self.read_reply(&mut buf, patience) {
            Ok(v) => v,
            Err(_) if patience.gave_up => {
                // With part of the reply taken, what follows on this connection is not a reply.
                if buf.is_empty() {
                    self.owed = true
                } else {
                    self.conn = None
                }
                return Err(self.abandoned(method));
            }
            Err(e) => {
                self.conn = None;
                return Err(self.failed(method, &e));
            }
        };
        if v.get("id").is_none() && v.get("ok").and_then(Value::as_bool) == Some(false) {
            // The app's refusals carry no id (too many connections, a line it would not read): it
            // ran nothing and closes the connection, so the next call starts a fresh one.
            self.conn = None;
            let why = v.get("error").and_then(Value::as_str).unwrap_or("unknown error");
            return Err(CallError::NothingRan {
                given_up: false,
                why: format!("the app at {} refused `{method}`: {why}; nothing was run", self.addr),
            });
        }
        if v.get("id") != Some(&json!(id)) {
            // Not the answer to this call: the stream is desynchronised (or the endpoint faulty), so
            // the connection is dropped and the next call starts a fresh one.
            self.conn = None;
            let why = format!(
                "the app at {}: reply id mismatch (expected {id}); connection dropped; operation may have completed; inspect state before retrying",
                self.addr
            );
            return Err(CallError::MayHaveRun { given_up: false, why });
        }
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(CallError::Answered(v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string()))
        }
    }

    /// Read and drop the reply the app still owes to a call given up, if any. False when the caller
    /// gave up meanwhile. A connection that has no such reply to give is dropped: the next one is
    /// fresh, and nothing of the call that waits here was sent on it.
    fn settle(&mut self, patience: &mut Patience) -> bool {
        if !self.owed {
            return true;
        }
        // Nothing was sent since that call, so its id is the last one given.
        let id = self.next_id - 1;
        let mut buf = Vec::new();
        let reply = self.read_reply(&mut buf, patience);
        if patience.gave_up && buf.is_empty() && reply.is_err() {
            return false;
        }
        self.owed = false;
        if !reply.is_ok_and(|v| v.get("id") == Some(&json!(id))) {
            self.conn = None;
        }
        !patience.gave_up
    }

    /// One reply line. `buf` holds what was taken of it, also on an error.
    fn read_reply(&mut self, buf: &mut Vec<u8>, patience: &mut Patience) -> std::io::Result<Value> {
        let Some((reader, _)) = self.conn.as_mut() else {
            return Err(std::io::Error::new(ErrorKind::NotConnected, "not connected to the app"));
        };
        if !read_line_capped(&mut Asking { reader, patience }, buf, MAX_REPLY_BYTES)? {
            return Err(std::io::Error::new(ErrorKind::UnexpectedEof, "control channel closed"));
        }
        if buf.len() > MAX_REPLY_BYTES {
            return Err(std::io::Error::new(ErrorKind::InvalidData, format!("control reply longer than {MAX_REPLY_BYTES} bytes")));
        }
        let reply = std::str::from_utf8(buf).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
        serde_json::from_str(reply.trim()).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, format!("bad reply from app: {e}")))
    }

    /// The line did not go out whole.
    pub(super) fn cut_short(&self, method: &str, e: &std::io::Error, went_out: bool, given_up: bool) -> CallError {
        match (given_up, went_out) {
            (false, _) => self.failed(method, e),
            (true, true) => self.abandoned(method),
            (true, false) => self.unsent(method, "before it was sent"),
        }
    }

    /// Given up before anything went out.
    fn unsent(&self, method: &str, when: &str) -> CallError {
        CallError::NothingRan { given_up: true, why: format!("the app at {}: `{method}` cancelled {when}: nothing was sent", self.addr) }
    }

    /// Given up once it was sent.
    fn abandoned(&self, method: &str) -> CallError {
        let why = format!(
            "the app at {}: `{method}` failed: cancelled; the app may still finish what it was asked, which can't be stopped from here; operation may have completed; inspect state before retrying",
            self.addr
        );
        CallError::MayHaveRun { given_up: true, why }
    }

    /// The connection failed once the call was sent.
    fn failed(&self, method: &str, e: &std::io::Error) -> CallError {
        let why = format!("the app at {}: `{method}` failed: {e}; operation may have completed; inspect state before retrying", self.addr);
        CallError::MayHaveRun { given_up: false, why }
    }
}
