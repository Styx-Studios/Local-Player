//! The running app's control channel (`local-player-rs --control PORT`): one JSON request per line
//! (`{"id": ., "method": ., "params": .}`), one JSON reply per line
//! (`{"id": ., "ok": true, "result": .}` or `{"id": ., "ok": false, "error": .}`). It is the
//! protocol [`craft_mcp::remote::Remote`] speaks, so `local-player-rs mcp --connect PORT` drives the
//! window through it and an agent sees the same commands the palette has.
//!
//! The listener is loopback only (`127.0.0.1`) and exists only while the app is started with
//! `--control`. Reaching the port is not enough to drive the window: every connection goes through
//! the suite's gate (`craft_mcp::control_auth::Gate`), and its first line must be
//! `{"id": ., "method": "auth", "params": {"token": .}}` with the run's token. A connection that
//! does not send it is answered `authentication required` (or `busy`, when the gate's places are
//! taken) and closed before any line it sent runs; at most [`craft_mcp::control_auth::AuthLimits`]
//! `max_authenticated` (8) connections are served at once. The token is the one given with
//! `--control-token`, else `LOCALPLAYER_CONTROL_TOKEN`, else a random one written for the real port
//! to `control-PORT.token` in the user's folder ([`Control::start`]). When no token can be set up
//! the channel does not open. What the commands may touch is confined by `--automation-read-root`
//! when it is given.
//!
//! Requests are answered by the window's own frame ([`Control::pump`]): the connection threads only
//! queue them, so the commands run with the app's state and the window stays responsive.

use std::ffi::OsString;
use std::io::BufReader;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use craft_mcp::control_auth::{AcceptLoop, AuthLimits, ChannelName, ControlStream, Gate, GateEvent, ServerToken, Token};
use craft_mcp::jsonrpc::{read_line_capped, write_line};
use serde_json::{Value, json};

/// The control channel's name in the suite's scheme: it names the token folder (`.localplayer`,
/// `localplayer`) and the variable a chosen token may come from (`LOCALPLAYER_CONTROL_TOKEN`). It
/// is the product's name: the binary is `local-player-rs`, but a channel name has no hyphen, and
/// the `-rs` of the repository is not part of the product.
pub const CHANNEL: &str = "localplayer";

/// [`CHANNEL`] as the suite's [`ChannelName`]. (Not `channel`: that is `mpsc::channel` here.)
pub fn channel_name() -> Result<ChannelName, String> {
    ChannelName::new(CHANNEL)
}

/// Longest accepted request line: parameters carry paths, not documents.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Most requests one frame runs: a client flooding the port must not freeze the window.
pub const MAX_PER_FRAME: usize = 64;

/// One request waiting for the window's frame.
pub struct Request {
    pub method: String,
    pub params: Value,
    pub reply: Sender<Result<Value, String>>,
}

/// How long an update waits for one reply: a client that stopped reading must not hold it for ever.
const REPLY_LIMIT: Duration = Duration::from_secs(10);

/// The requests that arrived and whose reply is not written yet, by when they came.
#[derive(Clone, Default)]
struct Answering(Arc<Mutex<Vec<Instant>>>);

/// One of them, until dropped.
struct Answer {
    all: Answering,
    since: Instant,
}

impl Answering {
    fn begin(&self) -> Answer {
        let since = Instant::now();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(since);
        Answer { all: self.clone(), since }
    }

    fn is_any(&self, limit: Duration) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|since| since.elapsed() < limit)
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        let mut all = self.all.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = all.iter().position(|since| *since == self.since) {
            all.swap_remove(at);
        }
    }
}

/// The listening control channel of a running app.
///
/// It owns the run's [`ServerToken`] and the gate's [`AcceptLoop`]. The app keeps the `Control` in
/// its state (`PlayerApp::control`), which the main thread drops when the window closes: the token
/// file is removed, the loop stops and the port closes. Nothing removes the file when the process
/// is killed, when the session ends under it, or on a panic that does not unwind to the app's state:
/// the file then stays until the next run on the same port replaces it. The app has no
/// `std::process::exit` after the channel opens; one added later must drop the `Control` first.
pub struct Control {
    port: u16,
    requests: Receiver<Request>,
    answering: Answering,
    // Field order is drop order: the token file goes while the port is still this app's. With the port
    // closed first, another run could take it and write its own file, for this one to remove.
    token: ServerToken,
    _accepting: AcceptLoop,
}

impl Control {
    /// Listen on `127.0.0.1:port` with the run's token: `flag` (`--control-token`), else `variable`
    /// (the value of `LOCALPLAYER_CONTROL_TOKEN`, which `main` took out of the environment first
    /// thing; invalid is an error naming it), else a generated one written to the user's folder
    /// (`%USERPROFILE%\.localplayer` on Windows, `$XDG_RUNTIME_DIR/localplayer` or
    /// `~/.cache/localplayer` elsewhere) for the real port. Fails when the port is taken, so a second
    /// app started with the same port does not silently steal the requests, and when no token can
    /// be set up: the channel never opens without one.
    pub fn start(port: u16, flag: Option<Token>, variable: Option<OsString>) -> Result<Self, String> {
        let name = channel_name()?;
        Self::start_with(port, AuthLimits::default(), |listener| ServerToken::establish_with_variable(&name, listener, flag, variable))
    }

    /// [`Control::start`] with the gate's `limits` and the token set up by `establish` on the bound
    /// listener (tests: short limits, and `TestTokenDir::establish` on a temporary folder, never the
    /// user's own).
    pub fn start_with(port: u16, limits: AuthLimits, establish: impl FnOnce(&TcpListener) -> std::io::Result<ServerToken>) -> Result<Self, String> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e} (choose another port)"))?;
        let port = listener.local_addr().map_err(|e| format!("control listener: {e}"))?.port();
        // The listener is dropped (the port closed) when this fails: no channel without a token.
        let token = establish(&listener)
            .map_err(|e| format!("cannot set up the control token for 127.0.0.1:{port}: {e} (the control channel stays closed)"))?;
        for stale in token.stale_files() {
            // A file an earlier run left, which a client may still read; never a token. Not
            // `eprintln!`: it panics when the write fails, and with the token file written a panic
            // that does not unwind would leave it behind.
            say!("local-player-rs: {stale}");
        }
        let gate = Gate::with_limits(token.token().clone(), limits).on_event(reporter());
        let refusing = gate.clone();
        let (tx, requests) = channel();
        let answering = Answering::default();
        let begun = answering.clone();
        let accepting = gate
            .spawn(listener, move |reader, writer| serve_client(&refusing, reader, writer, &tx, &begun))
            .map_err(|e| format!("cannot start the control listener: {e}"))?;
        Ok(Self { port, requests, answering, token, _accepting: accepting })
    }

    /// The file the generated token was written to; `None` for a token the user chose.
    pub fn token_file(&self) -> Option<&Path> {
        self.token.file()
    }

    /// The port the channel listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether a client still waits for a reply, or for the end of one: closing the app now would
    /// cut it.
    pub fn is_answering(&self) -> bool {
        self.answering.is_any(REPLY_LIMIT)
    }

    /// Answer the requests that arrived, in order, and return how many ran.
    pub fn pump(&mut self, mut dispatch: impl FnMut(&str, &Value) -> Result<Value, String>) -> usize {
        let mut served = 0;
        while served < MAX_PER_FRAME {
            match self.requests.try_recv() {
                Ok(request) => {
                    let outcome = dispatch(&request.method, &request.params);
                    // The caller may have given up (its own timeout) and dropped the receiver:
                    // there is nobody left to tell, which is not this app's error.
                    let _ = request.reply.send(outcome);
                    served += 1;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        served
    }
}

/// The gate's callback: what the user needs to hear (the listener failing, the machine out of
/// threads), handed to a thread of its own that writes it to stderr. The callback runs on the
/// gate's threads, the accepting one included, so it never writes itself: a write to stderr blocks
/// when stderr is a full pipe, and a blocked accepting thread would hold the window's close in the
/// loop's stop. It only `try_send`s to a bounded channel, dropping the line when the channel is
/// full, and never panics. Floods and handshakes are routine and not logged. The writing thread
/// ends when the gate (and with it the sender) is dropped; without a thread, nothing is logged.
fn reporter() -> impl Fn(GateEvent) + Send + Sync + 'static {
    let (report, reports) = std::sync::mpsc::sync_channel::<String>(64);
    let logging = std::thread::Builder::new().name("control-log".into()).spawn(move || {
        for line in reports {
            // A failed write is dropped: a panic here would end the logging for a full pipe.
            say!("local-player-rs: control: {line}");
        }
    });
    // No thread: the receiver is gone and every `try_send` fails, which is the "nothing logged".
    drop(logging);
    move |event| {
        let worth_saying = match &event {
            GateEvent::AcceptFailed { retry_in, .. } => !retry_in.is_zero(),
            GateEvent::NoThread { .. } => true,
            _ => false,
        };
        if worth_saying {
            // Full or closed: the line is dropped rather than waited for.
            let _ = report.try_send(format!("{event:?}"));
        }
    }
}

/// Answer one authenticated client: one request per line, one reply per line, until it hangs up
/// or stays idle past the gate's idle timeout (600 s; the read fails and the connection closes
/// without a word). `reader` may already hold a request sent in the same write as the token.
fn serve_client(gate: &Gate, mut reader: BufReader<ControlStream>, mut writer: ControlStream, tx: &Sender<Request>, answering: &Answering) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_line_capped(&mut reader, &mut line, MAX_LINE_BYTES) {
            Ok(true) => {}
            _ => return,
        }
        if line.len() > MAX_LINE_BYTES {
            gate.refuse_and_close(&mut reader, &mut writer, "request line too long");
            return;
        }
        let request = match std::str::from_utf8(&line).map_err(|_| "the request is not UTF-8".to_string()).and_then(parse) {
            Ok(request) => request,
            Err(why) => {
                gate.refuse_and_close(&mut reader, &mut writer, &why);
                return;
            }
        };
        // Until the reply is written, at the end of this turn.
        let _answer = answering.begin();
        let (reply_tx, reply_rx) = channel();
        let queued = Request { method: request.method, params: request.params, reply: reply_tx };
        if tx.send(queued).is_err() {
            gate.refuse_and_close(&mut reader, &mut writer, "the app is closing");
            return;
        }
        let outcome = match reply_rx.recv() {
            Ok(outcome) => outcome,
            Err(_) => {
                gate.refuse_and_close(&mut reader, &mut writer, "the app closed the request");
                return;
            }
        };
        let body = match outcome {
            Ok(result) => json!({"id": request.id, "ok": true, "result": result}),
            Err(error) => json!({"id": request.id, "ok": false, "error": error}),
        };
        if write_line(&mut writer, &body.to_string()).is_err() {
            return;
        }
    }
}

struct Parsed {
    id: Value,
    method: String,
    params: Value,
}

/// One request line: `{"id": ., "method": ., "params": .}`. The id goes back untouched; without one
/// the client could not match the reply, so it is required.
fn parse(line: &str) -> Result<Parsed, String> {
    let value: Value = serde_json::from_str(line.trim()).map_err(|e| format!("bad request JSON: {e}"))?;
    let Value::Object(mut object) = value else { return Err("a request must be a JSON object".into()) };
    let id = object.remove("id").ok_or("missing `id`")?;
    if !(id.is_string() || id.is_number()) {
        return Err("`id` must be a string or a number".into());
    }
    let method = object.remove("method").and_then(|m| m.as_str().map(str::to_string)).ok_or("missing string `method`")?;
    let params = object.remove("params").unwrap_or(Value::Null);
    Ok(Parsed { id, method, params })
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
