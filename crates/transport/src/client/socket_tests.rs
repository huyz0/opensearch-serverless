//! Tests; compiled only under `#[cfg(test)]` from the parent module. A
//! request is not written to a socket its peer already closed, nor to one
//! already marked dead: the call ends `Unreached`, safe to place elsewhere.

// ARITH: test deadlines are a few seconds from now; an overflow panics the
// test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashMap;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use super::socket::send_and_wait;
use super::{CallError, Connection};
use crate::secure::ChannelWriter;
use crate::traffic::Traffic;
use crate::version::WireVersion;

/// A connection over a loopback socket, and the socket's far end.
fn connection() -> (Connection, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (theirs, _) = listener.accept().unwrap();
    let connection = Connection {
        writer: Mutex::new(ChannelWriter::Plain(ours)),
        waiters: Mutex::new(HashMap::new()),
        in_flight: AtomicUsize::new(0),
        dead: AtomicBool::new(false),
        retired: AtomicBool::new(false),
        version: WireVersion::SHELL,
        ephemeral_id: "eph".to_owned(),
        node_id: "n".to_owned(),
        node: None,
    };
    (connection, theirs)
}

/// Sends `frame` on `connection` with a short deadline; whether it was
/// written, and how the call ended.
fn send(connection: &Connection) -> (bool, Result<(), CallError>) {
    let (_waiter, answer) = sync_channel(1);
    let mut written = false;
    let ended = send_and_wait(
        connection,
        b"frame",
        &answer,
        (Instant::now() + Duration::from_millis(300), &|| false),
        &Traffic::default(),
        || written = true,
    )
    .map(|_| ());
    (written, ended)
}

#[cfg(unix)]
#[test]
fn a_socket_its_peer_closed_takes_no_request_and_the_call_is_unreached() {
    let (connection, theirs) = connection();
    drop(theirs);
    // The end reaches this socket a moment after the far end closes.
    let writer = connection.writer.lock().unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while !writer.peer_closed() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(writer);
    let (written, ended) = send(&connection);
    assert!(!written);
    assert!(matches!(ended, Err(CallError::Unreached)), "{ended:?}");
    assert!(
        connection.dead.load(Ordering::Acquire),
        "kept out of the pool"
    );
    assert!(connection.closed_by_peer(), "and left for another socket");
}

#[cfg(unix)]
#[test]
fn a_socket_its_peer_closed_is_found_before_a_call_and_marked_dead() {
    let (connection, theirs) = connection();
    assert!(!connection.closed_by_peer(), "open");
    assert!(!connection.dead.load(Ordering::Acquire));
    drop(theirs);
    let until = Instant::now() + Duration::from_secs(2);
    while !connection.closed_by_peer() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(connection.dead.load(Ordering::Acquire));
}

#[test]
fn a_socket_marked_dead_takes_no_request() {
    let (connection, mut theirs) = connection();
    connection.dead.store(true, Ordering::Release);
    let (written, ended) = send(&connection);
    assert!(!written);
    assert!(matches!(ended, Err(CallError::Unreached)), "{ended:?}");
    theirs
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut byte = [0u8; 1];
    assert!(theirs.read(&mut byte).is_err(), "nothing reached the peer");
}

#[test]
fn an_open_socket_takes_the_request() {
    let (connection, mut theirs) = connection();
    let (written, ended) = send(&connection);
    assert!(written);
    assert!(matches!(ended, Err(CallError::Timeout)), "{ended:?}");
    let mut frame = [0u8; 5];
    theirs.read_exact(&mut frame).unwrap();
    assert_eq!(&frame, b"frame");
}
