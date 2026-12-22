//! Why a client did not get an authenticated connection, told apart so the app can act on it.

use std::fmt;
use std::io::ErrorKind;
use std::time::Duration;

/// Why a client did not get an authenticated connection to the app.
///
/// The app shows it as is: neither [`fmt::Display`] nor `Debug` holds a token, and what the port
/// answered appears only as a short excerpt with control characters replaced, and not at all when
/// it holds 8 or more characters in a row of the token that was sent (in any letter case). [`ConnectError::NotListening`] is the place for a hint
/// such as "start the app with `--control PORT`" ([`ConnectError::nobody_listening`]); on Windows
/// it also comes from a live app whose queue of connections to accept is full (Windows retries a
/// refused connection, so a closed port ends in the same timeout).
#[derive(Debug)]
#[non_exhaustive]
pub enum ConnectError {
    /// The address is not one the token may go to (not loopback, a host name with no IPv4
    /// loopback address), or it does not resolve. Nothing was sent.
    Address(String),
    /// No token to send: none was given, and the app's file for the port is not where it would
    /// be. Nothing was sent.
    NoToken(String),
    /// A token was given or found but cannot be used: the variable is not a token, or a token
    /// file is unreadable, a link, or holds no token. Nothing was sent.
    BadToken(String),
    /// Nothing took the connection at the address: the app is not running there.
    NotListening(std::io::Error),
    /// The connection was not taken within the connect timeout (outside Windows, where a closed
    /// port refuses at once: something is there and does not accept).
    ConnectTimedOut(std::io::Error),
    /// The port took the connection and did not answer the token in time: not the app's control
    /// port, or an app that hangs.
    TimedOut(Duration),
    /// The app answered that it is busy (every place taken), or closed the connection before
    /// answering the token. The text says which.
    Busy(String),
    /// The app refused the token.
    Refused,
    /// The port answered the token with something that is not the control channel's answer (an
    /// older app without a token, another program): an excerpt of it.
    Foreign(String),
    /// The connection or the socket failed otherwise.
    Io(std::io::Error),
}

impl ConnectError {
    /// Nothing listens at the address: the one case where "start the app" is the right advice.
    pub fn nobody_listening(&self) -> bool {
        matches!(self, Self::NotListening(_))
    }

    /// The closest [`std::io::ErrorKind`], for a caller that deals in `std::io::Error`.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Address(_) | Self::Refused => ErrorKind::PermissionDenied,
            Self::NoToken(_) => ErrorKind::NotFound,
            Self::BadToken(_) => ErrorKind::InvalidData,
            Self::NotListening(e) => match e.kind() {
                ErrorKind::TimedOut => ErrorKind::ConnectionRefused,
                kind => kind,
            },
            Self::ConnectTimedOut(_) => ErrorKind::TimedOut,
            Self::Foreign(_) => ErrorKind::InvalidData,
            Self::TimedOut(_) => ErrorKind::TimedOut,
            Self::Busy(_) => ErrorKind::ResourceBusy,
            Self::Io(e) => e.kind(),
        }
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Address(why) | Self::NoToken(why) | Self::BadToken(why) => f.write_str(why),
            Self::NotListening(e) => write!(f, "nothing is listening there ({e})"),
            Self::ConnectTimedOut(e) => write!(f, "the port did not take the connection in time ({e})"),
            Self::Foreign(answer) => write!(f, "the port did not answer like the app's control channel: {answer}"),
            Self::TimedOut(after) => {
                write!(f, "the port took the connection but did not answer the token within {after:?} (is it the app's control port?)")
            }
            Self::Busy(detail) => f.write_str(detail),
            Self::Refused => {
                f.write_str("the app refused the control token (is the token variable or the app's token file for this port out of date?)")
            }
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ConnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotListening(e) | Self::ConnectTimedOut(e) | Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<ConnectError> for std::io::Error {
    fn from(e: ConnectError) -> Self {
        Self::new(e.kind(), e)
    }
}

/// Longest excerpt of a peer's answer shown in an error, in characters.
const EXCERPT_CHARS: usize = 200;

/// The shortest piece of the token that hides an answer when found in it.
const TOKEN_WINDOW: usize = 8;

/// What a peer answered, fit for an error message: at most [`EXCERPT_CHARS`] characters, control
/// characters (terminal escapes among them) replaced, and nothing at all when, ignoring letter
/// case, it holds any [`TOKEN_WINDOW`] characters in a row of `sent` (a listener that echoes the
/// token back, whole, cut, or in other case). Fewer characters of the token, or the token spread
/// with other characters between them, are not looked for.
///
/// An answer that is exactly one of the crate's own refusals ([`super::REFUSED`], [`super::BUSY`],
/// [`super::BUSY_CONNECTIONS`]) is shown as it is, whatever the token: a token chosen by hand may
/// share 8 characters with them (`authentication-secret-1`), and those texts are no secret.
pub(crate) fn excerpt(answer: &str, sent: &str) -> String {
    if [super::REFUSED, super::BUSY, super::BUSY_CONNECTIONS].contains(&answer.trim()) {
        return format!("{:?}", answer.trim());
    }
    let lower = answer.to_lowercase();
    let sent: Vec<char> = sent.to_lowercase().chars().collect();
    let holds_token = if sent.len() < TOKEN_WINDOW {
        lower.contains(&sent.iter().collect::<String>())
    } else {
        sent.windows(TOKEN_WINDOW).any(|w| lower.contains(&w.iter().collect::<String>()))
    };
    if holds_token {
        return "(not shown: the answer holds the token that was sent, or part of it)".into();
    }
    let mut out: String = answer.trim().chars().take(EXCERPT_CHARS).map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect();
    if answer.trim().chars().nth(EXCERPT_CHARS).is_some() {
        out.push('…');
    }
    format!("{out:?}")
}
