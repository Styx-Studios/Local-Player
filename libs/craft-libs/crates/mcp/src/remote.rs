//! The bridge from an MCP server to a running app: its loopback JSON control channel.
//!
//! An app started with `--control PORT` listens on `127.0.0.1:PORT`, one JSON request per line
//! (`{"id": ., "method": ., "params": .}`) and one JSON reply per line
//! (`{"id": ., "ok": true, "result": .}` or `{"id": ., "ok": false, "error": .}`). [`Remote`] speaks
//! exactly that, reconnecting per call, so an agent that starts before the app catches up once the
//! app opens its port instead of losing the server for its whole session. A caller that may stop
//! waiting uses [`Remote::call_cancellable`].
//!
//! [`normalize_addr`] is what `mcp --connect PORT` takes: a bare port becomes loopback, and a host
//! that isn't loopback is refused. A loopback port is not authentication: an app whose channel
//! requires a token ([`crate::control_auth`]) is reached with [`Remote::lazy_authenticated`], which
//! sends the token first on every connection and only to loopback addresses.

use std::io::BufReader;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::control_auth::{
    ClientAuth, ConnectError, ControlStream, Dial, TokenSource, authenticated_connection, connect_failure, loopback_candidates,
};

mod call;
#[cfg(test)]
mod call_tests;
mod reach;

pub use call::CallError;
pub(crate) use call::{Patience, wait_for_bytes};

#[cfg(any(test, feature = "testing"))]
pub(crate) use reach::{FirstAnswer, reach_app_in, reach_app_waiting};
pub use reach::{PROBE_HANDSHAKE_TIMEOUT, Target, reach_app, reach_app_with_variable, reach_app_within};

/// The control port the apps use when given none.
pub const DEFAULT_PORT: u16 = 7979;
/// The address that port lives at.
pub const DEFAULT_ADDR: &str = "127.0.0.1:7979";

/// Longest accepted reply line (bytes, without the newline). The apps answer small JSON objects
/// except for images, which reach tens of megabytes; anything longer is refused and the connection
/// dropped, so a faulty endpoint can't make the bridge buffer without bound.
const MAX_REPLY_BYTES: usize = 256 * 1024 * 1024;
/// How long one connection attempt waits before trying the next address.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
/// How long a reply may take. The apps answer within 60 s (their own timeout); leave headroom.
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);
/// How long an app has to answer the token.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// The address `--connect` names: `PORT` (loopback), `HOST:PORT`, or `localhost:PORT`. Anything
/// that isn't a loopback host is refused: this channel is a local one. The error says what is
/// expected and never repeats what was typed, which may be a token given to the wrong option.
pub fn normalize_addr(raw: &str) -> Result<String, String> {
    const FORM: &str = "--connect needs an address: give PORT or HOST:PORT";
    const PORT: &str = "--connect needs an address with a port: a port is 1 to 65535";
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("--connect needs an address or a port".into());
    }
    let port_of = |port: &str| port.parse::<u16>().ok().filter(|port| *port != 0).ok_or(PORT);
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(format!("127.0.0.1:{}", port_of(raw)?));
    }
    let (host, port) = raw.rsplit_once(':').ok_or(FORM)?;
    let port = port_of(port)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host {
        "127.0.0.1" | "localhost" => Ok(format!("{host}:{port}")),
        "::1" => Ok(format!("[::1]:{port}")),
        "" => Err(FORM.into()),
        _ => Err("--connect needs an address on this machine (127.0.0.1, localhost or [::1]): the control channel is loopback only".into()),
    }
}

/// A fresh connection to `addr` that has sent the token `auth` finds and had it accepted. Only
/// loopback addresses are tried (for a host name, its IPv4 ones); a failed connection moves on to
/// the next address, and the token is written on one connection only: a refused or failed
/// handshake ends the attempt.
fn connect_with_token(addr: &str, auth: &ClientAuth, patience: &mut Patience) -> Result<(BufReader<ControlStream>, ControlStream), ConnectError> {
    let port =
        addr.rsplit_once(':').and_then(|(_, port)| port.parse::<u16>().ok()).ok_or_else(|| ConnectError::Address(format!("{addr}: no port")))?;
    let token = auth.source.find_token(port)?;
    let candidates = loopback_candidates(addr).map_err(|e| ConnectError::Address(e.to_string()))?;
    let dial = Dial { connect_timeout: CONNECT_TIMEOUT, handshake_timeout: auth.handshake_timeout, reply_timeout: REPLY_TIMEOUT };
    authenticated_connection(addr, candidates, &token, dial, patience)
}

/// A running app, reached through its loopback control port. `Debug` never shows a token.
#[derive(Debug)]
pub struct Remote {
    addr: String,
    /// The token sent first on every connection, for an app whose channel requires one.
    auth: Option<ClientAuth>,
    conn: Option<(BufReader<ControlStream>, ControlStream)>,
    /// The last call sent was given up, and the app still owes its reply on `conn`.
    owed: bool,
    /// A call is running, or was when its caller's callback panicked.
    mid_call: bool,
    next_id: u64,
}

impl Remote {
    /// Connect to `addr` now, failing when nothing is listening. `addr` should come from
    /// [`normalize_addr`].
    pub fn connect(addr: &str) -> std::io::Result<Self> {
        let mut r = Self::lazy(addr);
        r.reconnect()?;
        Ok(r)
    }

    /// An app that may not be running yet: the first call tries, and every call tries again, so an
    /// MCP client that starts before the app works once the app opens its port.
    pub fn lazy(addr: &str) -> Self {
        Self { addr: addr.to_string(), auth: None, conn: None, owed: false, mid_call: false, next_id: 1 }
    }

    /// An app whose control channel requires a token ([`crate::control_auth`]): like
    /// [`Remote::lazy`], and every connection first sends the token `source` finds (looked up
    /// again on each reconnection, so a restarted app's new token is picked up). The token only
    /// goes to loopback addresses, and a host name (`localhost`) only to its IPv4 ones (`[::1]`
    /// only when written as such). When `addr` resolves to several, a connection that fails moves
    /// on to the next; the token is sent on the first connection made and nowhere else.
    pub fn lazy_authenticated(addr: &str, source: TokenSource) -> Self {
        Self { auth: Some(ClientAuth { source, handshake_timeout: HANDSHAKE_TIMEOUT }), ..Self::lazy(addr) }
    }

    /// [`Remote::lazy_authenticated`], connecting (and authenticating) now. The error says why, in
    /// a way the caller can act on ([`ConnectError::nobody_listening`]).
    pub fn connect_authenticated(addr: &str, source: TokenSource) -> Result<Self, ConnectError> {
        Self::connect_authenticated_within(addr, source, HANDSHAKE_TIMEOUT)
    }

    /// [`Remote::connect_authenticated`], giving the app `first_answer` to answer the token on this
    /// first connection, in place of 30 s: a port held by a program that takes the connection and
    /// says nothing is [`ConnectError::TimedOut`] after that long. Later reconnections have the
    /// usual 30 s ([`Remote::with_handshake_timeout`] changes it).
    pub fn connect_authenticated_within(addr: &str, source: TokenSource, first_answer: Duration) -> Result<Self, ConnectError> {
        let mut r = Self::lazy_authenticated(addr, source).with_handshake_timeout(first_answer);
        r.reconnect()?;
        Ok(r.with_handshake_timeout(HANDSHAKE_TIMEOUT))
    }

    /// How long the app has to answer the token on every connection from now on (default 30 s). No
    /// effect on a bridge without a token.
    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        if let Some(auth) = &mut self.auth {
            auth.handshake_timeout = timeout;
        }
        self
    }

    /// How long the app has to answer the token (`None`: a bridge without a token).
    #[cfg(test)]
    pub(crate) fn handshake_timeout(&self) -> Option<Duration> {
        self.auth.as_ref().map(|auth| auth.handshake_timeout)
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    fn reconnect(&mut self) -> Result<(), ConnectError> {
        self.reconnect_while(&mut Patience::endless())
    }

    fn reconnect_while(&mut self, patience: &mut Patience) -> Result<(), ConnectError> {
        self.conn = None;
        if let Some(auth) = &self.auth {
            let conn = connect_with_token(&self.addr, auth, patience)?;
            self.conn = Some(conn);
            return Ok(());
        }
        let addrs = self.addr.to_socket_addrs().map_err(|e| ConnectError::Address(format!("cannot resolve {}: {e}", self.addr)))?;
        let mut last = None;
        for sa in addrs {
            match TcpStream::connect_timeout(&sa, CONNECT_TIMEOUT) {
                Ok(s) => {
                    s.set_nodelay(true).ok();
                    s.set_read_timeout(Some(REPLY_TIMEOUT)).map_err(ConnectError::Io)?;
                    let s = ControlStream::from(s);
                    self.conn = Some((BufReader::new(s.clone()), s));
                    return Ok(());
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last.map_or_else(|| ConnectError::Address(format!("cannot resolve {}", self.addr)), connect_failure))
    }

    fn prepare_connection(&mut self, patience: &mut Patience) -> Result<(), ConnectError> {
        if let Some((_, stream)) = self.conn.as_ref() {
            stream.set_nonblocking(true).map_err(ConnectError::Io)?;
            let probe = stream.peek(&mut [0]);
            stream.set_nonblocking(false).map_err(ConnectError::Io)?;
            match probe {
                // Closed by the app, or holding bytes nobody asked for (an app that explains why it
                // closes): either way no reply to the next request can be read from it.
                Ok(_) => self.conn = None,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => self.conn = None,
            }
        }
        if self.conn.is_none() {
            self.reconnect_while(patience)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn a_bare_port_is_loopback() {
        assert_eq!(normalize_addr("7979").unwrap(), "127.0.0.1:7979");
        assert_eq!(normalize_addr(" 7981 ").unwrap(), "127.0.0.1:7981");
        assert_eq!(normalize_addr("127.0.0.1:7979").unwrap(), "127.0.0.1:7979");
        assert_eq!(normalize_addr("localhost:7979").unwrap(), "localhost:7979");
        assert_eq!(normalize_addr("[::1]:7979").unwrap(), "[::1]:7979");
    }

    #[test]
    fn a_non_loopback_host_or_bad_port_is_refused() {
        for bad in ["0", "99999", "192.168.1.5:7979", "example.com:80", "7979:80", ":7979", ""] {
            assert!(normalize_addr(bad).is_err(), "{bad}");
        }
    }

    /// What was typed in place of the address may be a token given to the wrong option.
    #[test]
    fn a_refused_address_is_never_repeated() {
        for bad in
            ["s3cret", "s3cret:7979", "7979:s3cret", "s3cret:s3cret", "[s3cret]:80", "127.0.0.1:s3cret", ":s3cret", "99999", "s3cret.example:80"]
        {
            let e = normalize_addr(bad).unwrap_err();
            assert!(!e.contains("s3cret") && !e.contains("99999"), "{bad}: {e}");
            assert!(e.starts_with("--connect needs an address"), "{bad}: {e}");
        }
        assert!(normalize_addr("7979:80").unwrap_err().contains("loopback only"));
        assert!(normalize_addr("x").unwrap_err().contains("give PORT or HOST:PORT"));
        assert!(normalize_addr("127.0.0.1:x").unwrap_err().contains("a port is 1 to 65535"));
    }

    /// A one-connection stand-in for the app: one request, one reply.
    fn one_reply(reply: impl FnOnce(Value) -> Value + Send + 'static) -> (String, std::thread::JoinHandle<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(line.trim()).unwrap();
            let body = reply(request.clone());
            let mut writer = stream;
            writeln!(writer, "{body}").unwrap();
            request
        });
        (addr, handle)
    }

    #[test]
    fn a_call_round_trips_over_loopback() {
        let (addr, handle) = one_reply(|request| {
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            json!({"id": id, "ok": true, "result": {"mine": request["method"]}})
        });
        let mut remote = Remote::connect(&addr).unwrap();
        let result = remote.call("engine.execute", json!({"command": "select.all"})).unwrap();
        assert_eq!(result["mine"], "engine.execute");
        assert_eq!(handle.join().unwrap()["params"]["command"], "select.all");
    }

    #[test]
    fn an_error_reply_is_the_call_error() {
        let (addr, handle) = one_reply(|request| {
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            json!({"id": id, "ok": false, "error": "nothing selected"})
        });
        let mut remote = Remote::connect(&addr).unwrap();
        assert_eq!(remote.call("engine.execute", json!({})).unwrap_err(), "nothing selected");
        handle.join().unwrap();
    }

    #[test]
    fn a_lazy_bridge_that_finds_nothing_says_nothing_was_sent() {
        // A port bound without listening: connections are refused.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let mut remote = Remote::lazy(&addr);
        let e = remote.call("ping", json!({})).unwrap_err();
        assert!(e.contains("not reachable") && e.contains("nothing was sent"), "{e}");
    }
}
