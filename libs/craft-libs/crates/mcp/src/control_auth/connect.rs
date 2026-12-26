//! The client side: where the token may go, and the handshake.
//!
//! The token goes to at most one address per connection, and only to loopback. A host name
//! (`localhost`) is only tried on the IPv4 loopback addresses it resolves to: the apps listen on
//! `127.0.0.1`, and anything else on the machine may listen on `[::1]` at the same port. `[::1]`
//! is tried only when the user wrote that literal.

use std::io::{BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::error::excerpt;
use super::{ConnectError, ControlStream, REFUSED, Token, auth_line};
use crate::remote::{Patience, wait_for_bytes};

/// The addresses a client may send the token to for `addr` (`HOST:PORT`, as
/// [`crate::remote::normalize_addr`] gives it), in resolver order. An error when none is left.
pub fn loopback_candidates(addr: &str) -> std::io::Result<Vec<SocketAddr>> {
    let host = addr.rsplit_once(':').map_or(addr, |(host, _)| host);
    let literal = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok();
    let resolved: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
    let kept = filter_candidates(literal, resolved.iter().copied());
    if !kept.is_empty() {
        return Ok(kept);
    }
    let why = match resolved.iter().find(|sa| !sa.ip().is_loopback()) {
        Some(sa) => format!("{addr}: the control channel is loopback only, not {}", sa.ip()),
        None if resolved.is_empty() => format!("cannot resolve {addr}"),
        None => format!("{addr}: a host name is only tried on IPv4 loopback, where the apps listen; use 127.0.0.1"),
    };
    Err(std::io::Error::new(ErrorKind::PermissionDenied, why))
}

/// The resolved addresses that may get the token: loopback only, and IPv4 only unless the user
/// wrote an IP literal (`literal`).
pub(crate) fn filter_candidates(literal: bool, resolved: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    resolved.into_iter().filter(|sa| sa.ip().is_loopback() && (literal || sa.is_ipv4())).collect()
}

/// The first of `addrs` that `connect` reaches, skipping (without connecting) any address that
/// isn't loopback. Only the connection is tried here, never the token: a failed connection moves
/// on to the next address, and the error of the last attempt is the one returned.
pub fn connect_first<T>(
    label: &str,
    addrs: impl IntoIterator<Item = SocketAddr>,
    connect: impl FnMut(&SocketAddr) -> std::io::Result<T>,
) -> std::io::Result<T> {
    dial_first(label, addrs, connect).map_err(|e| match e {
        Dialed::NoLoopback(why) => std::io::Error::new(ErrorKind::PermissionDenied, why),
        Dialed::Unresolved(why) => std::io::Error::new(ErrorKind::NotFound, why),
        Dialed::Failed(e) => e,
    })
}

/// Why [`dial_first`] reached nothing: its own refusals kept apart from the system's errors (a
/// firewall's `PermissionDenied` is not "not loopback").
#[derive(Debug)]
pub(crate) enum Dialed {
    /// Every address was skipped: none is loopback.
    NoLoopback(String),
    /// There was no address at all.
    Unresolved(String),
    /// The last connection attempt failed.
    Failed(std::io::Error),
}

/// [`connect_first`] with its own refusals typed.
pub(crate) fn dial_first<T>(
    label: &str,
    addrs: impl IntoIterator<Item = SocketAddr>,
    mut connect: impl FnMut(&SocketAddr) -> std::io::Result<T>,
) -> Result<T, Dialed> {
    let mut tried = None;
    let mut skipped = None;
    for sa in addrs {
        if !sa.ip().is_loopback() {
            skipped.get_or_insert_with(|| format!("{label}: the control channel is loopback only, not {}", sa.ip()));
            continue;
        }
        match connect(&sa) {
            Ok(conn) => return Ok(conn),
            Err(e) => tried = Some(e),
        }
    }
    Err(match (tried, skipped) {
        (Some(e), _) => Dialed::Failed(e),
        (None, Some(why)) => Dialed::NoLoopback(why),
        (None, None) => Dialed::Unresolved(format!("cannot resolve {label}")),
    })
}

/// A failed connection attempt, classified: refused (or, on Windows, which retries a refused
/// connection until the timeout, timed out) is [`ConnectError::NotListening`]; a timeout elsewhere
/// is [`ConnectError::ConnectTimedOut`]; anything else (a firewall, no route) is
/// [`ConnectError::Io`].
pub(crate) fn connect_failure(e: std::io::Error) -> ConnectError {
    match e.kind() {
        ErrorKind::ConnectionRefused => ConnectError::NotListening(e),
        ErrorKind::TimedOut | ErrorKind::WouldBlock if cfg!(windows) => ConnectError::NotListening(e),
        ErrorKind::TimedOut | ErrorKind::WouldBlock => ConnectError::ConnectTimedOut(e),
        _ => ConnectError::Io(e),
    }
}

/// Connect to the first of `addrs` that answers ([`dial_first`]), then run `handshake` on that
/// one connection only: a handshake that fails ends here, so the token is written to at most one
/// address.
pub(crate) fn authenticate_first<C>(
    label: &str,
    addrs: impl IntoIterator<Item = SocketAddr>,
    connect: impl FnMut(&SocketAddr) -> std::io::Result<C>,
    handshake: impl FnOnce(&mut C) -> Result<(), ConnectError>,
) -> Result<C, ConnectError> {
    let mut conn = dial_first(label, addrs, connect).map_err(|e| match e {
        Dialed::NoLoopback(why) | Dialed::Unresolved(why) => ConnectError::Address(why),
        Dialed::Failed(e) => connect_failure(e),
    })?;
    handshake(&mut conn)?;
    Ok(conn)
}

/// The timeouts of one authenticated connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Dial {
    pub(crate) connect_timeout: Duration,
    pub(crate) handshake_timeout: Duration,
    /// The read timeout the connection is left with once authenticated.
    pub(crate) reply_timeout: Duration,
}

/// A connection to the first of `addrs` that answers, which has sent `token` and had it accepted.
/// The handshake runs outside the connection attempt ([`authenticate_first`]): a refused token is
/// never sent on to the next address.
pub(crate) fn authenticated_connection(
    label: &str,
    addrs: Vec<SocketAddr>,
    token: &Token,
    dial: Dial,
    patience: &mut Patience,
) -> Result<(BufReader<ControlStream>, ControlStream), ConnectError> {
    let stream = authenticate_first(
        label,
        addrs,
        |sa| TcpStream::connect_timeout(sa, dial.connect_timeout),
        |stream| client_handshake(stream, token, dial.handshake_timeout, patience),
    )?;
    stream.set_read_timeout(Some(dial.reply_timeout)).map_err(ConnectError::Io)?;
    let stream = ControlStream::from(stream);
    Ok((BufReader::new(stream.clone()), stream))
}

/// Longest answer to the token read, in bytes.
const MAX_ANSWER: usize = 64 * 1024;

/// Send the `auth` line on a fresh connection and read the app's answer within `timeout` (in all,
/// not per read). The answer is read a byte at a time, so nothing after it is taken from the
/// connection. A caller that gives up meanwhile ends it with an [`ConnectError::Io`].
pub(crate) fn client_handshake(stream: &mut TcpStream, token: &Token, timeout: Duration, patience: &mut Patience) -> Result<(), ConnectError> {
    stream.set_nodelay(true).map_err(ConnectError::Io)?;
    stream.write_all(format!("{}\n", auth_line(0, token)).as_bytes()).and_then(|()| stream.flush()).map_err(dropped)?;
    // Measured from here, not up to an instant: any `timeout` is good, however long.
    let started = Instant::now();
    let mut answer = Vec::new();
    while answer.last() != Some(&b'\n') && answer.len() < MAX_ANSWER {
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(ConnectError::TimedOut(timeout));
        }
        match wait_for_bytes(stream, left, patience) {
            Ok(()) => {}
            Err(e) if patience.gave_up => return Err(ConnectError::Io(e)),
            Err(e) if e.kind() == ErrorKind::TimedOut => return Err(ConnectError::TimedOut(timeout)),
            Err(e) => return Err(dropped(e)),
        }
        let mut byte = [0u8];
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(ConnectError::Busy(
                    "the port closed the connection before answering the token: the app is busy, or this is not its control port".into(),
                ));
            }
            Ok(_) => answer.push(byte[0]),
            // The byte seen went away: the top of the loop waits again, in the time that is left.
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(e) => return Err(dropped(e)),
        }
    }
    let text = String::from_utf8_lossy(&answer);
    let parsed = serde_json::from_str::<Value>(text.trim()).ok();
    if parsed.as_ref().and_then(|v| v.get("ok")).and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    match parsed.as_ref().and_then(|v| v.get("error")).and_then(Value::as_str) {
        Some(REFUSED) => Err(ConnectError::Refused),
        Some(e) if e.starts_with("busy") => Err(ConnectError::Busy(format!("the app answered {}", excerpt(e, token.as_str())))),
        Some(e) => Err(ConnectError::Foreign(excerpt(e, token.as_str()))),
        None => Err(ConnectError::Foreign(excerpt(&text, token.as_str()))),
    }
}

/// A connection the port dropped (reset, aborted) before answering the token: the app turned it
/// away, or the port is not the app's.
fn dropped(e: std::io::Error) -> ConnectError {
    if matches!(e.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) {
        ConnectError::Busy(format!(
            "the port dropped the connection before answering the token ({e}): the app is busy, or this is not its control port"
        ))
    } else {
        ConnectError::Io(e)
    }
}
