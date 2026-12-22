//! One connection's handshake, the refusals a client can still read, and the authenticated
//! connection handed to the app.
//!
//! Every refusal (a wrong token, a stranger, a connection let go, no place among the authenticated
//! ones, a line the app turns down) is one JSON line without an id, then a polite close: the FIN
//! first, then what the peer had sent or sends meanwhile is read and dropped for a short grace. A
//! close with unread input resets the connection, and on Windows a reset throws away the refusal
//! the peer had not read yet (seen as `os error 10053`/`10054`, and a client that cannot tell
//! "refused" from "may have run").

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use super::events::{Events, GateEvent, HandshakeOutcome, emit};
use super::gate::{DrainPlace, Gate, Live, Place};
use super::{AuthLimits, BUSY, BUSY_CONNECTIONS, MAX_AUTH_LINE, Token, check_first_line};

/// How often a connection waiting for its first line looks whether a newer one took its place.
const EVICTION_CHECK: Duration = Duration::from_millis(10);

/// Why a handshake failed. The peer was answered (no id) and the connection closed in every case
/// but [`HandshakeError::Io`] (when the answer could not be written).
#[derive(Debug)]
#[non_exhaustive]
pub enum HandshakeError {
    /// A first line that is not the `auth` request with the right token (wrong, missing, not
    /// JSON, another method): answered [`super::REFUSED`].
    Refused,
    /// [`super::MAX_AUTH_LINE`] bytes without a newline: answered [`super::REFUSED`].
    TooLong,
    /// No complete first line within [`AuthLimits::timeout`]: answered [`super::REFUSED`].
    TimedOut,
    /// The peer closed before a complete first line.
    Closed,
    /// A newer connection took this one's waiting place before its first line arrived: answered
    /// [`super::BUSY`].
    Evicted,
    /// The right token, with every place for an authenticated connection taken: answered
    /// [`super::BUSY_CONNECTIONS`] in place of `authenticated`.
    Busy,
    /// The socket failed.
    Io(std::io::Error),
}

/// A connection that holds a waiting place; [`Admitted::handshake`] it on its own thread.
#[derive(Debug)]
pub struct Admitted {
    stream: TcpStream,
    place: Place,
    live: Live,
    token: Arc<Token>,
    authenticated: Arc<AtomicUsize>,
    draining: Arc<AtomicUsize>,
    limits: AuthLimits,
    events: Events,
}

impl Admitted {
    pub(crate) fn new(stream: TcpStream, place: Place, live: Live, gate: &Gate) -> Self {
        Self {
            stream,
            place,
            live,
            token: Arc::clone(&gate.token),
            authenticated: Arc::clone(&gate.authenticated),
            draining: Arc::clone(&gate.draining),
            limits: gate.limits,
            events: gate.events.clone(),
        }
    }

    /// Read and answer the first line. `Ok` once the peer sent the right token and got a place
    /// among the authenticated connections (it was answered
    /// `{"id":…,"ok":true,"result":{"authenticated":true}}`); `Err` after the refusal was sent and
    /// the connection closed. The waiting place is given back either way, before the app serves.
    pub fn handshake(self) -> Result<Authenticated, HandshakeError> {
        let events = self.events.clone();
        let result = self.answer();
        let outcome = match &result {
            Ok(_) => HandshakeOutcome::Authenticated,
            Err(HandshakeError::Refused) => HandshakeOutcome::Refused,
            Err(HandshakeError::TooLong) => HandshakeOutcome::TooLong,
            Err(HandshakeError::TimedOut) => HandshakeOutcome::TimedOut,
            Err(HandshakeError::Closed) => HandshakeOutcome::Closed,
            Err(HandshakeError::Evicted) => HandshakeOutcome::Evicted,
            Err(HandshakeError::Busy) => HandshakeOutcome::Busy,
            Err(HandshakeError::Io(e)) => HandshakeOutcome::Io(e.kind()),
        };
        emit(&events, GateEvent::Handshake(outcome));
        result
    }

    /// [`Admitted::handshake`] without the event. The handshake count ([`Gate::handshakes`]) is
    /// held until the refusal's drain ends, or until the `authenticated` reply is written.
    fn answer(self) -> Result<Authenticated, HandshakeError> {
        let Self { stream: mut writer, place, live: _live, token, authenticated, draining, limits, events } = self;
        let drains = limits.max_handshakes.saturating_sub(limits.max_pending);
        // A refusal is drained only with a place for it; without one it is answered and closed.
        let refuse = |reader: &mut BufReader<TcpStream>, writer: &mut TcpStream, why: &str| match DrainPlace::take(&draining, drains) {
            Some(_held) => refuse_then_close(reader, writer, why, limits.refused_grace),
            None => {
                refuse_without_drain(writer, why, limits.refused_grace);
                emit(&events, GateEvent::ClosedWithoutDrain);
            }
        };
        let read = writer.try_clone().map_err(HandshakeError::Io)?;
        let mut reader = BufReader::new(read);
        let deadline = Instant::now().checked_add(limits.timeout).unwrap_or_else(Instant::now);
        // A peer that proved the token is not waiting any more, even if a newer connection took
        // its place meanwhile.
        let verdict =
            read_first_line(&mut reader, deadline, &place).and_then(|line| check_first_line(&line, &token).map_err(|_| HandshakeError::Refused));
        drop(place);
        let (reply, held) = match verdict {
            Ok(reply) => match AuthenticatedPlace::take(&authenticated, limits.max_authenticated) {
                Some(held) => (reply, held),
                None => {
                    refuse(&mut reader, &mut writer, BUSY_CONNECTIONS);
                    return Err(HandshakeError::Busy);
                }
            },
            Err(e) => {
                let why = if matches!(e, HandshakeError::Evicted) { BUSY } else { super::REFUSED };
                if !matches!(e, HandshakeError::Io(_)) {
                    refuse(&mut reader, &mut writer, why);
                }
                return Err(e);
            }
        };
        reader
            .get_ref()
            .set_read_timeout(limits.idle_timeout)
            .and_then(|()| writer.set_write_timeout(limits.write_timeout))
            .and_then(|()| writeln!(writer, "{reply}"))
            .map_err(HandshakeError::Io)?;
        Ok(Authenticated { reader, writer, place: held })
    }
}

/// Read the first line, newline included, within `deadline` and [`MAX_AUTH_LINE`] bytes, giving up
/// as soon as a newer connection takes `place`.
///
/// The timeout goes on the handle the reader reads (on Windows one set on the other handle of a
/// `try_clone` pair did not apply), and is shortened before every read, so a peer sending one byte
/// at a time can't stretch it; each read waits at most [`EVICTION_CHECK`].
fn read_first_line(reader: &mut BufReader<TcpStream>, deadline: Instant, place: &Place) -> Result<String, HandshakeError> {
    let mut line = Vec::new();
    while line.last() != Some(&b'\n') {
        if line.len() >= MAX_AUTH_LINE {
            return Err(HandshakeError::TooLong);
        }
        if place.evicted() {
            // Let go: whatever already arrived still counts (a token sent before the eviction).
            return finish_without_waiting(reader, line);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HandshakeError::TimedOut);
        }
        reader.get_ref().set_read_timeout(Some(left.min(EVICTION_CHECK))).map_err(HandshakeError::Io)?;
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {
                continue;
            }
            Err(e) => return Err(HandshakeError::Io(e)),
        };
        if buf.is_empty() {
            return Err(HandshakeError::Closed);
        }
        let room = MAX_AUTH_LINE - line.len();
        let take = buf.iter().take(room).position(|b| *b == b'\n').map_or(buf.len().min(room), |i| i + 1);
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
    }
    // Not UTF-8 is not JSON: the same refusal as any other wrong line.
    String::from_utf8(line).map_err(|_| HandshakeError::Refused)
}

/// The rest of the first line, from what already arrived only: the line if it is complete,
/// [`HandshakeError::Evicted`] if not.
fn finish_without_waiting(reader: &mut BufReader<TcpStream>, mut line: Vec<u8>) -> Result<String, HandshakeError> {
    reader.get_ref().set_nonblocking(true).map_err(HandshakeError::Io)?;
    let mut ended = false;
    while line.last() != Some(&b'\n') && line.len() < MAX_AUTH_LINE && !ended {
        match reader.fill_buf() {
            Ok([]) => ended = true,
            Ok(buf) => {
                let room = MAX_AUTH_LINE - line.len();
                let take = buf.iter().take(room).position(|b| *b == b'\n').map_or(buf.len().min(room), |i| i + 1);
                line.extend_from_slice(&buf[..take]);
                reader.consume(take);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            // Nothing more to take without waiting (would block), or the socket failed: what was
            // read decides, and an incomplete line is the eviction it is.
            Err(_) => ended = true,
        }
    }
    reader.get_ref().set_nonblocking(false).map_err(HandshakeError::Io)?;
    if line.last() != Some(&b'\n') {
        return Err(HandshakeError::Evicted);
    }
    String::from_utf8(line).map_err(|_| HandshakeError::Refused)
}

/// Answer `{"ok":false,"error":why}` (no id) and close at once, without the drain: the peer may
/// read a reset instead of the line if it sends more.
fn refuse_without_drain(writer: &mut TcpStream, why: &str, grace: Duration) {
    // The connection closes either way; a peer that can't read the reason loses nothing.
    let _ = writer.set_write_timeout(Some(grace.max(Duration::from_millis(1))));
    let _ = writeln!(writer, "{}", json!({"ok": false, "error": why}));
    let _ = writer.shutdown(Shutdown::Write);
}

/// Answer `{"ok":false,"error":why}` (no id) and close politely.
pub(crate) fn refuse_then_close(reader: &mut BufReader<TcpStream>, writer: &mut TcpStream, why: &str, grace: Duration) {
    // The connection closes either way; a peer that can't read the reason loses nothing.
    let _ = writer.set_write_timeout(Some(grace.max(Duration::from_millis(1))));
    let _ = writeln!(writer, "{}", json!({"ok": false, "error": why}));
    close_politely(writer, reader, grace);
}

/// Close after a refusal so the peer can still read it: send the FIN, then drain what the peer had
/// already sent, or sends before it sees the FIN (a request pipelined after the token, the token of
/// a client that was let go before it wrote it), for up to `grace`, at most 64 KiB.
fn close_politely(out: &TcpStream, reader: &mut BufReader<TcpStream>, grace: Duration) {
    const MAX_DRAIN: usize = 64 << 10;
    if out.shutdown(Shutdown::Write).is_err() {
        return;
    }
    let until = Instant::now().checked_add(grace).unwrap_or_else(Instant::now);
    let mut sink = [0u8; 4 << 10];
    let mut drained = 0;
    while drained < MAX_DRAIN {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || reader.get_ref().set_read_timeout(Some(left)).is_err() {
            break;
        }
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// A connection whose peer sent the right token, holding a place among the authenticated ones.
/// Read the requests through its reader: it may already hold a request the peer sent in the same
/// write as the token.
#[derive(Debug)]
pub struct Authenticated {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    place: AuthenticatedPlace,
}

impl Authenticated {
    /// Run the app's request loop `serve` on the buffered reading half and the writing half,
    /// holding the place among the authenticated connections until it returns.
    pub fn serve<R>(self, serve: impl FnOnce(BufReader<TcpStream>, TcpStream) -> R) -> R {
        let Self { reader, writer, place } = self;
        let result = serve(reader, writer);
        drop(place);
        result
    }

    /// The buffered reading half, the writing half, and the place: keep the place as long as the
    /// connection is served (dropping it lets another client in).
    pub fn into_parts(self) -> (BufReader<TcpStream>, TcpStream, AuthenticatedPlace) {
        (self.reader, self.writer, self.place)
    }
}

/// A place among the authenticated connections ([`AuthLimits::max_authenticated`]); dropping it
/// gives the place back.
#[derive(Debug)]
#[must_use = "dropping the place lets another client in while this connection is still served"]
pub struct AuthenticatedPlace(Arc<AtomicUsize>);

impl AuthenticatedPlace {
    fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < max).then_some(n + 1)).ok().map(|_| Self(Arc::clone(count)))
    }
}

impl Drop for AuthenticatedPlace {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
