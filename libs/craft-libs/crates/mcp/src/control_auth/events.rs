//! What the gate tells the app about its connections ([`super::Gate::on_event`]): never a token,
//! never a byte a client sent.

use std::sync::Arc;
use std::time::Duration;

/// Something that happened at the gate, for the app's log or its tests.
#[derive(Debug)]
#[non_exhaustive]
pub enum GateEvent {
    /// The listener failed to accept. For a connection that went before it was taken (aborted,
    /// reset, interrupted) `retry_in` is zero and the loop goes on; otherwise it waits `retry_in`
    /// (doubling up to 5 s while accepts keep failing) before it tries again.
    AcceptFailed { error: std::io::Error, retry_in: Duration },
    /// No thread could be started for a connection: it was closed (its client sees a busy app).
    NoThread { error: std::io::Error },
    /// A refused connection found no place to drain ([`super::AuthLimits::max_handshakes`]): it
    /// was answered and closed at once (a flood of connections let go). Frequent under a flood.
    ClosedWithoutDrain,
    /// A connection waiting for its first line gave its place to a newer one.
    LetGo,
    /// A handshake ended.
    Handshake(HandshakeOutcome),
    /// The accept loop stopped (its [`super::AcceptLoop`] was stopped or dropped).
    Stopped,
}

/// How a handshake ended, without the error's details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HandshakeOutcome {
    /// The right token, and a place among the authenticated connections.
    Authenticated,
    /// A wrong or missing token, not JSON, another method.
    Refused,
    /// A first line too long.
    TooLong,
    /// No first line in time.
    TimedOut,
    /// The peer closed first.
    Closed,
    /// Its waiting place went to a newer connection.
    Evicted,
    /// The right token with every authenticated place taken.
    Busy,
    /// The socket failed.
    Io(std::io::ErrorKind),
}

/// The app's callback, shared by the gate and its connections.
#[derive(Clone, Default)]
pub(crate) struct Events(pub(crate) Option<Arc<dyn Fn(GateEvent) + Send + Sync>>);

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Events(app callback)" } else { "Events(none)" })
    }
}

/// Tell the app, if it listens.
pub(crate) fn emit(events: &Events, event: GateEvent) {
    if let Some(f) = &events.0 {
        // A callback that panics is the app's bug, already reported by the panic hook; the gate
        // goes on, so the accept loop does not end with it (with `panic = "abort"` the process
        // ends there anyway).
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(event)));
    }
}
