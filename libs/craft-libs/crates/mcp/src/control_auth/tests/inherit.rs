//! A program the app starts while a client is connected (a browser, an editor, the update helper)
//! holds no copy of the connection: when the app lets the connection go, the other side sees it
//! at once, whether the app is the server or the client. On Windows a `TcpStream::try_clone` is an
//! inheritable handle, and a child would keep the connection open for as long as it runs.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use super::super::{AuthLimits, Gate, REFUSED, Token, TokenSource, auth_line};
use super::test_token;
use crate::remote::Remote;

/// Far more than a loopback close takes, far less than the child lives.
const SOON: Duration = Duration::from_secs(2);
/// How long the child stays when nobody stops it.
const CHILD_LIFE: Duration = Duration::from_secs(20);
/// Set for the copy of this test binary that is the child.
const CHILD: &str = "CRAFT_MCP_INHERIT_CHILD";

/// Not a test of its own: the program the "app" starts, which does nothing but stay.
#[test]
fn a_child_that_only_stays() {
    if std::env::var_os(CHILD).is_some() {
        std::thread::sleep(CHILD_LIFE);
    }
}

/// A program started now, with whatever this process lets a child inherit; stopped when dropped.
struct Program(Child);

impl Program {
    fn start() -> Self {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "control_auth::tests::inherit::a_child_that_only_stays", "--test-threads=1"])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }

    /// The proof is only one while the program lives.
    fn still_runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// An app that answers one request and closes the connection by dropping both halves.
fn one_request_app(token: Token, limits: AuthLimits) -> (SocketAddr, Gate) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let gate = Gate::with_limits(token, limits);
    let looping = gate.clone();
    std::thread::spawn(move || {
        looping.accept_loop(listener, |mut reader, mut writer| {
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                let _ = writeln!(writer, "{}", json!({"id": 2, "ok": true, "result": "bye"}));
            }
        });
    });
    (at, gate)
}

fn dial(at: SocketAddr) -> TcpStream {
    let client = TcpStream::connect(at).unwrap();
    client.set_read_timeout(Some(SOON)).unwrap();
    client
}

fn line_of(reader: &mut impl BufRead) -> String {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    line
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The client asks its one request and must read the reply and then the end.
fn ask_and_see_the_end(client: &TcpStream, reader: &mut BufReader<&TcpStream>, program: &mut Program) {
    writeln!(&mut &*client, "{}", json!({"id": 2, "method": "bye"})).unwrap();
    assert!(line_of(reader).contains("bye"));
    let started = Instant::now();
    let end = reader.read(&mut [0u8; 8]);
    assert!(matches!(end, Ok(0)), "the app closed, the client still waits after {:?}: {end:?}", started.elapsed());
    assert!(program.still_runs());
}

#[test]
fn a_program_started_during_the_connection_does_not_keep_it_open() {
    let token = test_token();
    let (at, _gate) = one_request_app(token.clone(), AuthLimits::default());
    let client = dial(at);
    let mut reader = BufReader::new(&client);
    writeln!(&mut &client, "{}", auth_line(1, &token)).unwrap();
    assert!(line_of(&mut reader).contains("\"authenticated\":true"));
    let mut program = Program::start();
    ask_and_see_the_end(&client, &mut reader, &mut program);
}

#[test]
fn a_program_started_during_the_handshake_does_not_keep_the_connection_open() {
    let token = test_token();
    let (at, gate) = one_request_app(token.clone(), AuthLimits::default());
    let client = dial(at);
    let mut reader = BufReader::new(&client);
    until("the client waiting", || gate.pending() == 1);
    // The handshake's thread is reading by now (if it is not, the test only proves less).
    std::thread::sleep(Duration::from_millis(100));
    let mut program = Program::start();
    writeln!(&mut &client, "{}", auth_line(1, &token)).unwrap();
    assert!(line_of(&mut reader).contains("\"authenticated\":true"));
    ask_and_see_the_end(&client, &mut reader, &mut program);
}

/// A refused client reads the refusal and the end either way (the server sends the FIN itself);
/// what a copy of the socket would hide is that the server is gone, which the client's next bytes
/// are told by a reset.
#[test]
fn a_program_started_before_a_refusal_does_not_keep_the_refused_connection_open() {
    let limits = AuthLimits { refused_grace: Duration::from_millis(50), ..AuthLimits::default() };
    let (at, gate) = one_request_app(test_token(), limits);
    let client = dial(at);
    client.set_write_timeout(Some(SOON)).unwrap();
    let mut reader = BufReader::new(&client);
    until("the client waiting", || gate.pending() == 1);
    std::thread::sleep(Duration::from_millis(100));
    let mut program = Program::start();
    writeln!(&mut &client, "{}", auth_line(1, &test_token())).unwrap();
    assert!(line_of(&mut reader).contains(REFUSED));
    until("the refusal over", || gate.handshakes() == 0);
    let deadline = Instant::now() + SOON;
    let gone = loop {
        match (&client).write(b"x") {
            Err(e) => break e,
            Ok(_) => assert!(Instant::now() < deadline, "the server let the connection go, and it still takes bytes"),
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(matches!(gone.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe), "{gone:?}");
    assert!(program.still_runs());
}

/// The other side: a program started by `mcp` does not keep the app's place taken after the bridge
/// is gone.
#[test]
fn a_program_started_by_the_client_does_not_keep_the_apps_place() {
    let token = test_token();
    let (at, gate) = one_request_app(token.clone(), AuthLimits::default());
    let remote = Remote::connect_authenticated(&at.to_string(), TokenSource::Fixed(token)).unwrap();
    until("the place taken", || gate.authenticated() == 1);
    let mut program = Program::start();
    drop(remote);
    until("the place given back", || gate.authenticated() == 0);
    assert!(program.still_runs());
}

#[test]
fn a_program_started_by_a_client_without_a_token_does_not_keep_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::connect(&listener.local_addr().unwrap().to_string()).unwrap();
    let (server, _) = listener.accept().unwrap();
    server.set_read_timeout(Some(SOON)).unwrap();
    let mut program = Program::start();
    drop(remote);
    let end = (&server).read(&mut [0u8; 8]);
    assert!(matches!(end, Ok(0)), "the client closed, the app still waits: {end:?}");
    assert!(program.still_runs());
}
