//! What the feature `testing` gives an app's tests.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use super::super::testing::accept_within;

/// With nobody connecting, the wait ends at its deadline. (Somebody comes much later, so a wait
/// without one fails here instead of hanging.)
#[test]
fn accept_gives_up_at_its_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        drop(TcpStream::connect(at));
    });
    let started = Instant::now();
    let e = accept_within(&listener, Duration::from_millis(150)).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
    assert!(e.to_string().contains(&at.to_string()), "{e}");
    assert!((Duration::from_millis(150)..Duration::from_secs(2)).contains(&started.elapsed()), "{:?}", started.elapsed());
}

/// The connection reads as any other: it waits for bytes that are not there yet. So does the
/// listener's own `accept` afterwards.
#[test]
fn accept_gives_a_blocking_connection_and_leaves_the_listener_blocking() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let client = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        let mut first = TcpStream::connect(at).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        first.write_all(b"x").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        drop(TcpStream::connect(at).unwrap());
        first
    });
    let (mut stream, from) = accept_within(&listener, Duration::from_secs(5)).unwrap();
    let mut byte = [0];
    stream.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"x");
    listener.accept().unwrap();
    assert_eq!(client.join().unwrap().local_addr().unwrap(), from);
}
