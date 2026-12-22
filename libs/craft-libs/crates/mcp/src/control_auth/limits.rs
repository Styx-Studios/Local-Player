//! The gate's limits, which the app chooses (its tests choose short ones).

use std::time::Duration;

/// How the gate treats connections that have not authenticated yet, how many authenticated ones it
/// serves, and the timeouts an authenticated one is handed over with. [`super::Gate::with_limits`]
/// reads zeros as documented on each field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthLimits {
    /// How long a new connection may take to send its first line, in all (not per read). Zero is
    /// raised to 1 ms, and more than [`MAX_AUTH_TIMEOUT`] lowered to it.
    pub timeout: Duration,
    /// Connections waiting to authenticate at once. When a new one comes with every place taken,
    /// the one that has waited longest is let go (answered [`super::BUSY`] and closed): silent
    /// connections never keep the token's owner out. Zero is raised to 1.
    pub max_pending: usize,
    /// How long a refused connection is drained, so the peer can read the refusal before the
    /// close. Zero: no drain; more than [`MAX_REFUSED_GRACE`] is lowered to it.
    pub refused_grace: Duration,
    /// The read timeout an authenticated connection is left with. `None` or `Some(ZERO)`: none.
    /// The app's request loop sees it as a read error and closes the connection, without a word.
    pub idle_timeout: Option<Duration>,
    /// The write timeout an authenticated connection is left with. `None` or `Some(ZERO)`: none.
    pub write_timeout: Option<Duration>,
    /// Authenticated connections at once. A client with the right token past this is answered
    /// [`super::BUSY_CONNECTIONS`] in place of `authenticated`, and nothing it sent runs. The place
    /// is held while the app serves the connection ([`super::Authenticated::serve`]). Zero is
    /// raised to 1.
    pub max_authenticated: usize,
    /// Connections waiting to authenticate plus refused ones being drained (the drain that lets a
    /// client read its refusal, `refused_grace`): `max_handshakes - max_pending` places to drain. A
    /// refusal that finds no place (a flood of connections let go) is answered and closed at once,
    /// without the drain; its client may then read a reset instead of the line. A new connection is
    /// never closed for want of a place, so the token's owner always gets in line. Raised to at
    /// least `max_pending + 1`.
    ///
    /// The other handshakes are short and not counted against it: a connection let go notices it
    /// within 10 ms and is answered at once when no drain place is free. They are bounded by back
    /// pressure: with four times `max_handshakes` handshakes alive, the accepting thread of
    /// [`super::Gate::spawn`] and [`super::Gate::accept_loop`] takes no new connection until some
    /// end. The drain places hold in [`super::Admitted::handshake`] however it is called; an app with
    /// its own accept loop reads [`super::Gate::handshakes`] and [`super::Gate::draining`] for the
    /// rest.
    pub max_handshakes: usize,
}

/// The longest [`AuthLimits::timeout`]: a stranger never holds a waiting place longer.
pub const MAX_AUTH_TIMEOUT: Duration = Duration::from_secs(3600);
/// The longest [`AuthLimits::refused_grace`].
pub const MAX_REFUSED_GRACE: Duration = Duration::from_secs(10);

impl AuthLimits {
    /// These limits with the zeros read as each field documents.
    pub(crate) fn normalized(self) -> Self {
        let nonzero = |d: Option<Duration>| d.filter(|d| !d.is_zero());
        Self {
            timeout: self.timeout.clamp(Duration::from_millis(1), MAX_AUTH_TIMEOUT),
            max_pending: self.max_pending.max(1),
            refused_grace: self.refused_grace.min(MAX_REFUSED_GRACE),
            idle_timeout: nonzero(self.idle_timeout),
            write_timeout: nonzero(self.write_timeout),
            max_authenticated: self.max_authenticated.max(1),
            max_handshakes: self.max_handshakes.max(self.max_pending.max(1).saturating_add(1)),
        }
    }
}

impl Default for AuthLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_pending: 16,
            refused_grace: Duration::from_millis(250),
            idle_timeout: Some(Duration::from_secs(600)),
            write_timeout: Some(Duration::from_secs(30)),
            max_authenticated: 8,
            max_handshakes: 64,
        }
    }
}
