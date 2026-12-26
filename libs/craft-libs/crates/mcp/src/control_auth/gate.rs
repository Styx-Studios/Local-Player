//! The server side: the gate every connection goes through.
//!
//! The accepting thread hands every new connection to [`Gate::admit`], which takes one of the
//! gate's own places for connections still waiting to authenticate. With every place taken, the
//! connection that has waited longest is let go: it is told [`super::BUSY`] on its own thread and
//! closed, so connections that never send a byte cannot keep the token's owner out: a new
//! connection always gets a place, and the owner's token, sent as soon as it connects, is read even
//! if its place is taken before its thread looks (a flood can only slow the owner down).
//! The connection's thread then calls [`Admitted::handshake`] (see `handshake.rs`). Only an
//! [`super::Authenticated`] connection reaches the app, within [`AuthLimits::max_authenticated`].
//!
//! [`Gate::accept_loop`] and [`Gate::spawn`] (see `accept.rs`) are that whole loop; the app gives
//! them its own request loop.

use std::collections::VecDeque;
use std::fmt;
use std::io::BufReader;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::events::{Events, GateEvent, emit};
use super::handshake::{Admitted, refuse_then_close};
use super::{AuthLimits, ControlStream, Token};

/// The server's half of the handshake, shared by the accepting thread and the connections: the
/// token, the queue of connections waiting to authenticate, the counts of live handshakes and of
/// authenticated connections, the limits and the app's event callback.
#[derive(Clone)]
pub struct Gate {
    pub(crate) token: Arc<Token>,
    waiting: Arc<Mutex<Waiting>>,
    pub(crate) authenticated: Arc<AtomicUsize>,
    pub(crate) handshakes: Arc<AtomicUsize>,
    pub(crate) draining: Arc<AtomicUsize>,
    pub(crate) limits: AuthLimits,
    /// How long the accept loop lingers after closing its listener, before its thread ends (tests).
    #[cfg(test)]
    pub(crate) exit_delay: std::time::Duration,
    pub(crate) events: Events,
}

impl fmt::Debug for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gate")
            .field("pending", &self.pending())
            .field("handshakes", &self.handshakes())
            .field("draining", &self.draining())
            .field("authenticated", &self.authenticated())
            .field("limits", &self.limits)
            .field("events", &self.events)
            .finish_non_exhaustive()
    }
}

/// The connections waiting to authenticate, oldest first.
#[derive(Debug, Default)]
struct Waiting {
    next: u64,
    queue: VecDeque<(u64, Arc<AtomicBool>)>,
}

impl Gate {
    /// A gate for `token` with [`AuthLimits::default`].
    pub fn new(token: Token) -> Self {
        Self::with_limits(token, AuthLimits::default())
    }

    pub fn with_limits(token: Token, limits: AuthLimits) -> Self {
        Self {
            token: Arc::new(token),
            waiting: Arc::new(Mutex::new(Waiting::default())),
            authenticated: Arc::new(AtomicUsize::new(0)),
            handshakes: Arc::new(AtomicUsize::new(0)),
            draining: Arc::new(AtomicUsize::new(0)),
            limits: limits.normalized(),
            #[cfg(test)]
            exit_delay: std::time::Duration::ZERO,
            events: Events::default(),
        }
    }

    /// Make the accept loop linger after closing its listener (tests).
    #[cfg(test)]
    pub(crate) fn with_exit_delay(mut self, delay: std::time::Duration) -> Self {
        self.exit_delay = delay;
        self
    }

    /// Call `f` with every [`GateEvent`] (failed accepts, threads that could not start,
    /// connections let go or closed without the drain, how each handshake ended, the loop's stop).
    /// `f` runs on the gate's threads, the accepting one included, and must not block nor panic (a
    /// panic is caught and the gate goes on, unless the app aborts on panic); nor may it
    /// take a lock that the code which stops the loop ([`super::AcceptLoop::stop`], or dropping
    /// the [`super::AcceptLoop`]) holds meanwhile: the stop waits for the loop's thread, which
    /// would wait for the lock. Clones of the gate made before this call do not have it.
    pub fn on_event(mut self, f: impl Fn(GateEvent) + Send + Sync + 'static) -> Self {
        self.events = Events(Some(Arc::new(f)));
        self
    }

    /// The limits in force (zeros already read as [`AuthLimits`] documents).
    pub fn limits(&self) -> AuthLimits {
        self.limits
    }

    /// Connections waiting to authenticate now.
    pub fn pending(&self) -> usize {
        lock(&self.waiting).queue.len()
    }

    /// Handshakes alive now (waiting, or being answered and closed): see
    /// [`AuthLimits::max_handshakes`].
    pub fn handshakes(&self) -> usize {
        self.handshakes.load(Ordering::Acquire)
    }

    /// Refused connections being drained now (see [`AuthLimits::max_handshakes`]).
    pub fn draining(&self) -> usize {
        self.draining.load(Ordering::Acquire)
    }

    /// Authenticated connections holding a place now ([`AuthLimits::max_authenticated`]).
    pub fn authenticated(&self) -> usize {
        self.authenticated.load(Ordering::Acquire)
    }

    /// Take a place for `stream` among the connections waiting to authenticate. With every place
    /// taken, the connection that has waited longest gives its place up: unless its token has
    /// already arrived, its handshake ends with [`super::HandshakeError::Evicted`] after it is told
    /// [`super::BUSY`]. Call it on the accepting thread; it never reads and never waits on a peer.
    pub fn admit(&self, stream: TcpStream) -> Admitted {
        let evicted = Arc::new(AtomicBool::new(false));
        let mut let_go = 0;
        let id = {
            let mut waiting = lock(&self.waiting);
            while waiting.queue.len() >= self.limits.max_pending {
                match waiting.queue.pop_front() {
                    Some((_, oldest)) => {
                        oldest.store(true, Ordering::Release);
                        let_go += 1;
                    }
                    None => break,
                }
            }
            let id = waiting.next;
            waiting.next = waiting.next.wrapping_add(1);
            waiting.queue.push_back((id, Arc::clone(&evicted)));
            id
        };
        let place = Place { waiting: Arc::clone(&self.waiting), id, evicted };
        let live = Live::take(&self.handshakes);
        let admitted = Admitted::new(stream, place, live, self);
        // After the place is the connection's: a callback that panics leaves nothing behind.
        for _ in 0..let_go {
            emit(&self.events, GateEvent::LetGo);
        }
        admitted
    }

    /// Refuse a line of an authenticated client and close, so the client reads why: the app's own
    /// refusals (a line too long, not JSON, the app closing). Answers `{"ok":false,"error":error}`
    /// without an id (the client reads it as "nothing was run"), then closes politely, draining for
    /// this gate's [`AuthLimits::refused_grace`]. A close that skipped the drain could reset the
    /// connection, and on Windows the reset throws away the refusal.
    pub fn refuse_and_close(&self, reader: &mut BufReader<ControlStream>, writer: &mut ControlStream, error: &str) {
        refuse_then_close(reader, writer, error, self.limits.refused_grace);
    }
}

/// The lock of the waiting queue. A thread that panicked while holding it left the queue whole
/// (every change is one push, pop or retain), so a poisoned lock is used as is.
fn lock(waiting: &Mutex<Waiting>) -> std::sync::MutexGuard<'_, Waiting> {
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place to drain a refused connection ([`Gate::draining`]); dropping it gives it back.
#[derive(Debug)]
pub(crate) struct DrainPlace(Arc<AtomicUsize>);

impl DrainPlace {
    pub(crate) fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < max).then_some(n + 1)).ok().map(|_| Self(Arc::clone(count)))
    }
}

impl Drop for DrainPlace {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A handshake alive ([`Gate::handshakes`]); dropping it counts it out.
#[derive(Debug)]
pub(crate) struct Live(Arc<AtomicUsize>);

impl Live {
    pub(crate) fn take(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(count))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A place among the waiting connections; dropping it gives the place back (unless it was taken
/// away from it already).
#[derive(Debug)]
pub(crate) struct Place {
    waiting: Arc<Mutex<Waiting>>,
    id: u64,
    evicted: Arc<AtomicBool>,
}

impl Place {
    /// A newer connection took this place.
    pub(crate) fn evicted(&self) -> bool {
        self.evicted.load(Ordering::Acquire)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.waiting).queue.retain(|(id, _)| *id != self.id);
    }
}
