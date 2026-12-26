//! Where the token may go: loopback only, a host name only to IPv4, one address per connection.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::json;

use super::super::connect::{Dial, authenticate_first, authenticated_connection, client_handshake, filter_candidates};
use super::super::{AuthLimits, ConnectError, TokenSource, connect_first, loopback_candidates};
use super::gate::serve_on;
use super::test_token;
use crate::remote::{Patience, Remote};

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

#[test]
fn the_token_is_never_sent_to_an_address_that_is_not_loopback() {
    let tries = Cell::new(0);
    let e = connect_first("example:7979", [addr("192.0.2.1:7979"), addr("[2001:db8::1]:7979")], |_| {
        tries.set(tries.get() + 1);
        Ok(())
    })
    .unwrap_err();
    assert_eq!(tries.get(), 0, "no connection attempted");
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert!(e.to_string().contains("loopback only"), "{e}");
}

#[test]
fn a_host_name_is_only_tried_on_its_ipv4_loopback_addresses() {
    let resolved = [addr("[::1]:7"), addr("127.0.0.1:7"), addr("192.0.2.1:7"), addr("[::ffff:127.0.0.1]:7"), addr("0.0.0.0:7"), addr("127.9.9.9:7")];
    assert_eq!(filter_candidates(false, resolved), vec![addr("127.0.0.1:7"), addr("127.9.9.9:7")]);
    assert_eq!(filter_candidates(true, [addr("[::1]:7")]), vec![addr("[::1]:7")], "the IPv6 literal the user wrote");
    assert_eq!(loopback_candidates("[::1]:7").unwrap(), vec![addr("[::1]:7")]);
    assert_eq!(loopback_candidates("127.0.0.1:7").unwrap(), vec![addr("127.0.0.1:7")]);
    let named = loopback_candidates("localhost:7").expect("this test needs `localhost` to resolve to 127.0.0.1");
    assert!(named.iter().all(SocketAddr::is_ipv4), "{named:?}");
}

#[test]
fn a_failed_connection_moves_on_to_the_next_address() {
    let got = connect_first("localhost:7", [addr("127.0.0.2:7"), addr("127.0.0.1:7")], |sa| {
        if sa.ip().to_string() == "127.0.0.2" { Err(std::io::Error::new(ErrorKind::ConnectionRefused, "nothing listening")) } else { Ok(sa.port()) }
    })
    .unwrap();
    assert_eq!(got, 7);
}

#[test]
fn after_a_refused_token_the_next_address_gets_no_connection() {
    let connected = RefCell::new(Vec::new());
    let e = authenticate_first(
        "localhost:7",
        [addr("127.0.0.1:7"), addr("127.0.0.2:7")],
        |sa| {
            connected.borrow_mut().push(*sa);
            Ok(())
        },
        |()| Err(ConnectError::Refused),
    )
    .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert_eq!(*connected.borrow(), vec![addr("127.0.0.1:7")]);
}

#[test]
fn the_remote_refuses_an_address_that_is_not_loopback_without_connecting() {
    let started = Instant::now();
    let mut remote = Remote::lazy_authenticated("192.0.2.1:7979", TokenSource::Fixed(test_token()));
    let e = remote.call("doc.save", json!({})).unwrap_err();
    assert!(e.contains("loopback only"), "{e}");
    assert!(started.elapsed() < Duration::from_millis(400), "it tried to connect");
}

/// The probe of the review: the app listens on `127.0.0.1:P`, someone else on `[::1]:P`, and
/// `localhost` resolves to `[::1]` first on this machine. Where `[::1]` cannot be bound, the test
/// says so and checks the app side only.
#[test]
fn localhost_never_hands_the_token_to_a_listener_on_ipv6_loopback_where_one_can_be_bound() {
    let token = test_token();
    let app = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = app.local_addr().unwrap().port();
    let order: Vec<SocketAddr> = format!("localhost:{port}").to_socket_addrs().map(Iterator::collect).unwrap_or_default();
    let (tx, rx) = channel();
    match TcpListener::bind(("::1", port)) {
        Ok(rogue) => {
            std::thread::spawn(move || {
                if let Ok((s, _)) = rogue.accept() {
                    let mut line = String::new();
                    let _ = BufReader::new(s).read_line(&mut line);
                    let _ = tx.send(line);
                }
            });
        }
        Err(e) => eprintln!("[::1]:{port} cannot be bound here ({e}); localhost resolves to {order:?}: only the app side is checked"),
    }
    let (_at, _gate, outcomes) = serve_on(app, token.clone(), AuthLimits::default());
    let mut remote = Remote::lazy_authenticated(&format!("localhost:{port}"), TokenSource::Fixed(token));
    let reply = remote.call("doc.inspect", json!({}));
    assert_eq!(reply, Ok(json!("doc.inspect")), "this test needs `localhost` to resolve to 127.0.0.1");
    assert_eq!(outcomes.recv_timeout(Duration::from_secs(5)).unwrap(), "ok");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the listener on [::1] got a connection");
}

/// The invariant of the client's connection, on real sockets: the handshake is not part of the
/// connection attempt, so a refused token never moves on to the next address.
#[test]
fn a_refused_token_on_the_first_address_never_reaches_the_second() {
    let first = TcpListener::bind("127.0.0.1:0").unwrap();
    let second = TcpListener::bind("127.0.0.1:0").unwrap();
    second.set_nonblocking(true).unwrap();
    let addrs = vec![first.local_addr().unwrap(), second.local_addr().unwrap()];
    std::thread::spawn(move || {
        let (s, _) = first.accept().unwrap();
        let mut line = String::new();
        let _ = BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
        let mut s = s;
        let _ = std::io::Write::write_all(&mut s, b"{\"ok\":false,\"error\":\"authentication required\"}\n");
    });
    let dial = Dial { connect_timeout: Duration::from_secs(1), handshake_timeout: Duration::from_secs(5), reply_timeout: Duration::from_secs(5) };

    let e = authenticated_connection("two", addrs, &test_token(), dial, &mut Patience::endless()).unwrap_err();

    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
    assert_eq!(second.accept().map(|_| ()).unwrap_err().kind(), ErrorKind::WouldBlock, "the second address got a connection");
}

/// An app that answers the token a byte at a time, `pause` apart, and then keeps quiet.
fn dripping(answer: &'static str, pause: Duration) -> std::net::TcpStream {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut app = listener.accept().unwrap().0;
    std::thread::spawn(move || {
        for byte in answer.as_bytes() {
            std::thread::sleep(pause);
            if app.write_all(&[*byte]).is_err() {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(3));
    });
    client
}

/// The longest time a caller can give is no deadline, not one already past.
#[test]
fn an_endless_time_for_the_first_answer_does_not_run_out_at_once() {
    let mut stream = dripping("{\"ok\":true}\n", Duration::from_millis(1));
    client_handshake(&mut stream, &test_token(), Duration::MAX, &mut Patience::endless()).unwrap();
}

/// Asking the caller between the bytes of the answer (some later than the time between two
/// questions) loses none of it, and does not stretch the time the app has in all.
#[test]
fn a_handshake_that_can_be_given_up_keeps_every_byte_and_its_deadline() {
    let mut never = || false;
    let mut stream = dripping("{\"ok\":true}\n", Duration::from_millis(110));
    client_handshake(&mut stream, &test_token(), Duration::from_secs(10), &mut Patience::until(&mut never)).unwrap();

    let mut stream = dripping("{\"ok\":true}\n", Duration::from_millis(110));
    let (given, started) = (Duration::from_millis(450), Instant::now());
    let e = client_handshake(&mut stream, &test_token(), given, &mut Patience::until(&mut never)).unwrap_err();
    assert!(matches!(e, ConnectError::TimedOut(after) if after == given), "{e:?}");
    assert!((given..Duration::from_millis(1300)).contains(&started.elapsed()), "{:?}", started.elapsed());
}
