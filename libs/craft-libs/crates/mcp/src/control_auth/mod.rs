//! An authenticated control channel: the token every connection sends first.
//!
//! Anything on the machine can reach a loopback port, and so can a web page that POSTs
//! `text/plain` to `127.0.0.1:<port>`. So the first line of every connection must be
//! `{"id":…,"method":"auth","params":{"token":"…"}}`, carrying the secret the app made (or was
//! given) at start. The wire format is the one Local Sheets and Local Slides speak, so either can
//! move to this module without touching its clients.
//!
//! - [`Token`]: the secret, parsed once (at least [`MIN_TOKEN_LEN`] bytes, no control
//!   characters), compared in constant time and never printed by `Debug`.
//! - [`ChannelName`]: the app's name, which picks its token folder and its environment variable
//!   (`localsheets` → `LOCALSHEETS_CONTROL_TOKEN`). The crate keeps no list of apps.
//! - [`ServerToken`] and [`TokenDir`]: the server's token and the per-port file it is written to,
//!   named after the port the listener really has (so `--control 0` writes a file a client finds).
//! - [`Gate`]: the server side: [`Gate::accept_loop`] runs the handshake of every connection,
//!   with a small pool of places for connections that have not authenticated yet (the oldest
//!   gives way to a new one) and a limit of authenticated ones, and hands each authenticated
//!   connection to the app's request loop. [`Gate::refuse_and_close`] is the app's refusal of a line;
//!   [`Gate::on_event`] tells the app what happened. The connection is a [`ControlStream`], which
//!   no program the app starts inherits.
//! - [`TokenSource`] and [`crate::remote::Remote::lazy_authenticated`]: the client side, which
//!   finds the token and sends it to one loopback address per connection (a host name only to
//!   its IPv4 loopback addresses); [`ConnectError`] says why it could not.
//!   [`crate::remote::reach_app`] is the whole `mcp [--connect]` decision.
//! - [`take_token_flag`] and [`ClientTokenFlags`]: the `--control-token VALUE` argument (server
//!   and client) and `--control-token-file FILE` (client), strictly. [`option_name`] names an
//!   unknown option without what came stuck to it.
//! - `testing` (feature `testing`): temporary token folders and isolated child processes for an
//!   app's own tests.

mod accept;
mod client;
mod connect;
mod error;
mod events;
mod flag;
mod gate;
mod handshake;
mod limits;
mod server_token;
mod stream;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod token_file;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fmt;

use serde_json::{Value, json};

pub use accept::AcceptLoop;
pub(crate) use client::ClientAuth;
pub use client::{Lookup, TokenSource};
pub(crate) use connect::{Dial, authenticated_connection, connect_failure};
pub use connect::{connect_first, loopback_candidates};
pub use error::ConnectError;
pub use events::{GateEvent, HandshakeOutcome};
pub use flag::{ClientTokenFlags, NOT_SHOWN, TOKEN_FILE_FLAG, TOKEN_FLAG, option_name, take_token_flag};
pub use gate::Gate;
pub use handshake::{Admitted, Authenticated, AuthenticatedPlace, HandshakeError};
pub use limits::{AuthLimits, MAX_AUTH_TIMEOUT, MAX_REFUSED_GRACE};
pub use server_token::ServerToken;
pub use stream::ControlStream;
pub use token_file::TokenDir;

/// The method of the handshake line.
pub const AUTH_METHOD: &str = "auth";
/// Shortest token accepted, in bytes of UTF-8 (a generated one has 64 hex characters, 256 bits).
pub const MIN_TOKEN_LEN: usize = 16;
/// Longest first line read from a peer that has not authenticated yet, newline included. The
/// handshake line is well under 200 bytes; nothing longer is buffered for a stranger.
pub const MAX_AUTH_LINE: usize = 4096;
/// The one refusal every failed handshake gets, whatever was wrong, so it tells a stranger
/// nothing.
pub const REFUSED: &str = "authentication required";
/// What a server answers, without an id, to a connection still waiting to authenticate whose
/// place a newer connection took (every place was taken; the oldest gives way).
pub const BUSY: &str = "busy: too many connections waiting to authenticate";
/// What a client with the right token is answered, without an id and in place of the
/// `authenticated` reply, when every place for an authenticated connection is taken
/// ([`AuthLimits::max_authenticated`]).
pub const BUSY_CONNECTIONS: &str = "busy: too many control connections";

/// The control channel's secret. `Debug` never shows it, and `==` compares in constant time.
#[derive(Clone)]
pub struct Token(String);

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(self.0.as_bytes(), other.0.as_bytes())
    }
}

impl Eq for Token {}

/// Why a text is not a [`Token`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// Nothing, or only spaces.
    Empty,
    /// Fewer than [`MIN_TOKEN_LEN`] bytes.
    TooShort,
    /// A control character (a newline would break the token file and the handshake line).
    ControlCharacter,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "the control token is empty"),
            Self::TooShort => write!(f, "the control token must have at least {MIN_TOKEN_LEN} bytes"),
            Self::ControlCharacter => write!(f, "the control token must not contain control characters"),
        }
    }
}

impl std::error::Error for TokenError {}

impl Token {
    /// A token the user chose (flag, environment, file). Surrounding spaces are dropped.
    pub fn parse(raw: &str) -> Result<Self, TokenError> {
        let token = raw.trim();
        if token.is_empty() {
            return Err(TokenError::Empty);
        }
        if token.chars().any(char::is_control) {
            return Err(TokenError::ControlCharacter);
        }
        if token.len() < MIN_TOKEN_LEN {
            return Err(TokenError::TooShort);
        }
        Ok(Self(token.to_string()))
    }

    /// A fresh token: 256 random bits from the operating system, as lowercase hex.
    pub fn generate() -> std::io::Result<Self> {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(format!("no random numbers for the control token: {e}")))?;
        let mut hex = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            hex.push(char::from(DIGITS[usize::from(b >> 4)]));
            hex.push(char::from(DIGITS[usize::from(b & 15)]));
        }
        Ok(Self(hex))
    }

    /// The secret itself, for the handshake line and the token file only.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// The app a control channel belongs to: lowercase ASCII letters and digits, starting with a
/// letter (`localsheets`). It names the token folder and the environment variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelName(String);

impl ChannelName {
    /// `app` as a channel name, or why it can't be one.
    pub fn new(app: &str) -> Result<Self, String> {
        let valid = app.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && app.len() <= 64
            && app.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if valid {
            Ok(Self(app.to_string()))
        } else {
            Err(format!("{app:?} is not a control channel name (lowercase letters and digits, starting with a letter)"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The environment variable holding a token the user chose: `LOCALSHEETS_CONTROL_TOKEN`.
    pub fn env_var(&self) -> String {
        format!("{}_CONTROL_TOKEN", self.0.to_ascii_uppercase())
    }

    /// The token in this app's variable ([`ChannelName::env_var`]) whose value is `raw`, as the
    /// app read it (`std::env::var_os`) before removing it from its environment: `Ok(None)` when
    /// unset or blank, `Err` (naming the variable, never its value) when it is not valid text or
    /// not a token. The same reading [`ServerToken::establish`] and the client make of the
    /// environment.
    pub fn token_from_variable(&self, raw: Option<OsString>) -> Result<Option<Token>, String> {
        parse_env_value(&self.env_var(), raw)
    }
}

/// Compare two secrets without stopping at the first difference. Unequal lengths are unequal at
/// once (the length of a token isn't secret).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    // Keep the optimiser from turning the loop into an early exit.
    std::hint::black_box(diff) == 0
}

/// The handshake line a client sends first (without the newline).
pub fn auth_line(id: u64, token: &Token) -> String {
    json!({"id": id, "method": AUTH_METHOD, "params": {"token": token.as_str()}}).to_string()
}

/// Check a connection's first line. `Ok` is the reply to send before serving further requests;
/// `Err` is the reply for a refused connection, which the caller sends and then closes. The
/// refusal is the same whatever was wrong.
pub fn check_first_line(line: &str, token: &Token) -> Result<Value, Value> {
    let msg: Value = serde_json::from_str(line.trim()).map_err(|_| refused())?;
    if msg.get("method").and_then(Value::as_str) != Some(AUTH_METHOD) {
        return Err(refused());
    }
    let given = msg.get("params").and_then(|p| p.get("token")).and_then(Value::as_str).unwrap_or("");
    // Always compare, so a missing token costs the same as a wrong one. A `Token` is never empty.
    if constant_time_eq(given.as_bytes(), token.as_str().as_bytes()) {
        Ok(json!({"id": msg.get("id").cloned().unwrap_or(Value::Null), "ok": true, "result": {"authenticated": true}}))
    } else {
        Err(refused())
    }
}

/// The refusal line ([`REFUSED`]), without an id.
fn refused() -> Value {
    json!({"ok": false, "error": REFUSED})
}

/// The environment as `env` reads it, except the app's token variable, whose value is `variable`
/// (what the app read before removing it): the one environment every reader of the variable sees.
pub(crate) fn with_variable(
    name: &ChannelName,
    variable: Option<OsString>,
    env: impl Fn(&str) -> Option<OsString>,
) -> impl Fn(&str) -> Option<OsString> {
    let token_var = name.env_var();
    move |var: &str| if var == token_var { variable.clone() } else { env(var) }
}

/// The token in an environment variable `var` whose value is `raw`: `Ok(None)` when unset or
/// blank, `Err` (naming the variable, never its value) when it is not valid text or not a token.
pub(crate) fn parse_env_value(var: &str, raw: Option<OsString>) -> Result<Option<Token>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let raw = raw.into_string().map_err(|_| format!("{var} is not valid text"))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    Token::parse(&raw).map(Some).map_err(|e| format!("{var}: {e}"))
}
