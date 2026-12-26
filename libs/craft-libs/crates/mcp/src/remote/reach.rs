//! Where an `mcp` command sends its calls: the app at `--connect`, the app at the default port, or
//! a headless session of its own.

use std::ffi::OsString;
use std::time::Duration;

use super::{DEFAULT_ADDR, HANDSHAKE_TIMEOUT, Remote, normalize_addr};
use crate::control_auth::{
    ChannelName, ClientTokenFlags, ConnectError, Lookup, TOKEN_FILE_FLAG, TOKEN_FLAG, TokenSource, parse_env_value, with_variable,
};

/// How long the app at the default port has to answer the token the first time, when nobody named
/// the port: long enough for an app on a loaded machine (the gate answers on its own thread), short
/// enough that a port held by something else does not hold the MCP server. Later reconnections
/// have the usual 30 s.
pub const PROBE_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Where `mcp` sends its calls. Not `#[non_exhaustive]`: the crate is vendored into every app, and a
/// new way to end must stop each app's build until it decides what to do with it.
#[derive(Debug)]
pub enum Target {
    /// A running app, connected and authenticated.
    App(Remote),
    /// No app to drive: run a headless session. `why` is one line for the app's log.
    Headless { why: String },
}

/// Decide where `mcp` sends its calls, for the app `name`, from `--connect` (`connect`, raw: it is
/// normalized here) and the token flags ([`ClientTokenFlags::take`]). The token goes only to the
/// port the user named, or, unnamed, to the default port with the file this app's own run wrote for
/// it; the table is in the crate's README.
///
/// - `--connect ADDR`: the app there must answer; the token is the one given, else the named
///   file, else the app's variable, else the app's file for that port.
/// - A token flag without `--connect`: an error (a chosen token goes only where the user says,
///   and [`DEFAULT_ADDR`] is the default port of every app of the suite).
/// - Neither: if this app's file for the default port is there, its token is sent there (never
///   the variable), and the app has [`PROBE_HANDSHAKE_TIMEOUT`] to answer the first time.
///   [`Target::Headless`] when there is no such file (nothing is dialed), when nothing listens,
///   and when whoever listens is not this app's server (it refuses the token, does not speak the
///   control protocol, or does not answer in time): the `why` names the file. A busy app, a file
///   that cannot be read, an invalid variable or a socket error is an error. The file is never
///   removed here (a run starting now may be writing it).
///
/// Refusing a token flag with `--headless` or the automation roots is the app's
/// ([`ClientTokenFlags::refuse_if_chosen`]). An app that keeps the variable from the processes it
/// starts uses [`reach_app_with_variable`].
pub fn reach_app(name: &ChannelName, connect: Option<&str>, tokens: ClientTokenFlags) -> Result<Target, ConnectError> {
    reach_app_with_variable(name, connect, tokens, std::env::var_os(name.env_var()))
}

/// [`reach_app`] with the app's variable given as the app read it
/// (`std::env::var_os(name.env_var())`) before removing it from its environment. Same precedence
/// and errors as `reach_app` (the value is still never sent without `--connect`); the variable is
/// not read from the environment (the user's folders still are).
pub fn reach_app_with_variable(
    name: &ChannelName,
    connect: Option<&str>,
    tokens: ClientTokenFlags,
    variable: Option<OsString>,
) -> Result<Target, ConnectError> {
    reach_app_within(name, connect, tokens, variable, HANDSHAKE_TIMEOUT)
}

/// [`reach_app_with_variable`], giving the app at `--connect` `first_answer` to answer the token on
/// the first connection, in place of 30 s: an MCP client waits that long for the server to start
/// when the port is held by a program that takes the connection and says nothing. The error is then
/// [`ConnectError::TimedOut`]. Later reconnections have the usual 30 s, and without `--connect` the
/// first answer has [`PROBE_HANDSHAKE_TIMEOUT`], whatever is given here.
pub fn reach_app_within(
    name: &ChannelName,
    connect: Option<&str>,
    tokens: ClientTokenFlags,
    variable: Option<OsString>,
    first_answer: Duration,
) -> Result<Target, ConnectError> {
    let waits = FirstAnswer { named: first_answer, ..FirstAnswer::default() };
    reach_app_waiting(name, connect, tokens, DEFAULT_ADDR, waits, with_variable(name, variable, |var| std::env::var_os(var)))
}

/// How long the app has to answer the token on the first connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FirstAnswer {
    /// At the port the user named with `--connect`.
    pub(crate) named: Duration,
    /// At the default port, which nobody named.
    pub(crate) probe: Duration,
}

impl Default for FirstAnswer {
    fn default() -> Self {
        Self { named: HANDSHAKE_TIMEOUT, probe: PROBE_HANDSHAKE_TIMEOUT }
    }
}

/// [`reach_app`] with the default address and the environment given (tests: a free port, never the
/// process's environment nor the user's folder).
#[cfg(any(test, feature = "testing"))]
pub(crate) fn reach_app_in(
    name: &ChannelName,
    connect: Option<&str>,
    tokens: ClientTokenFlags,
    default_addr: &str,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<Target, ConnectError> {
    reach_app_waiting(name, connect, tokens, default_addr, FirstAnswer::default(), var)
}

/// [`reach_app_in`] with the first answer's time given: the whole decision.
pub(crate) fn reach_app_waiting(
    name: &ChannelName,
    connect: Option<&str>,
    tokens: ClientTokenFlags,
    default_addr: &str,
    waits: FirstAnswer,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<Target, ConnectError> {
    if let Some(raw) = connect {
        let addr = normalize_addr(raw).map_err(ConnectError::Address)?;
        return Remote::connect_authenticated_within(&addr, tokens.source_in(name, &var), waits.named).map(Target::App);
    }
    if tokens.chosen() {
        return Err(ConnectError::Address(format!(
            "{TOKEN_FLAG} and {TOKEN_FILE_FLAG} need --connect PORT: a chosen token goes only to the port given, and {default_addr} is the default port of every app of the suite"
        )));
    }
    // An invalid variable is the user's mistake, whatever the branch: said, not ignored.
    let env_var = name.env_var();
    let env_set = parse_env_value(&env_var, var(&env_var)).map_err(ConnectError::BadToken)?.is_some();
    let note = if env_set { format!("; {env_var} is only sent to a port given with --connect") } else { String::new() };
    let port = default_addr
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .ok_or_else(|| ConnectError::Address(format!("{default_addr}: no port")))?;
    let lookup = Lookup::port_files_in(name, cfg!(windows), &var);
    let Some((_, file)) = lookup.locate(port)? else {
        let looked = lookup.port_files_for(port).join(" or ");
        return Ok(Target::Headless { why: format!("no control token file for port {port} ({looked}): nothing was dialed{note}") });
    };
    let file = file.display();
    // What a user can do about an error after the token of the file was sent.
    let way_out = format!(
        "the token in {file} was sent to {default_addr}; if that file is left from an earlier run, delete it; or use --headless, or --connect PORT"
    );
    let mut remote = Remote::lazy_authenticated(default_addr, TokenSource::Lookup(lookup)).with_handshake_timeout(waits.probe);
    let why = match remote.reconnect() {
        // Once the app answered, a later reconnection has the usual time.
        Ok(()) => return Ok(Target::App(remote.with_handshake_timeout(HANDSHAKE_TIMEOUT))),
        Err(ConnectError::NotListening(e)) => format!(
            "{file} is for {default_addr}, where nothing listens ({e}): left by an earlier run, or the app there has its queue of connections waiting to be accepted full"
        ),
        Err(ConnectError::Refused) => format!(
            "whoever listens at {default_addr} did not accept the token in {file} (refused): the file was left by an earlier run, or another program holds the port"
        ),
        Err(e @ ConnectError::Foreign(_)) => format!(
            "whoever listens at {default_addr} did not accept the token in {file} ({e}): the file was left by an earlier run, or another program holds the port"
        ),
        Err(ConnectError::TimedOut(after)) => format!(
            "whoever listens at {default_addr} did not answer the token in {file} within {after:?}: the file was left by an earlier run, another program holds the port, or the app is too slow to answer"
        ),
        // The file went between the look and the connection: the app closed.
        Err(ConnectError::NoToken(_)) => format!("the control token file {file} went away: nothing was sent"),
        // After the token was sent: perhaps this app under load, so an error, but one that says
        // which file was used and the ways out.
        Err(ConnectError::Busy(why)) => return Err(ConnectError::Busy(format!("{why}; {way_out}"))),
        Err(ConnectError::ConnectTimedOut(e)) => return Err(ConnectError::ConnectTimedOut(std::io::Error::new(e.kind(), format!("{e}; {way_out}")))),
        Err(ConnectError::Io(e)) => return Err(ConnectError::Io(std::io::Error::new(e.kind(), format!("{e}; {way_out}")))),
        Err(e) => return Err(e),
    };
    Ok(Target::Headless { why: format!("{why}{note}") })
}
