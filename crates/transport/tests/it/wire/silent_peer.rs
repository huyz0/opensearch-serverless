//! A host that accepts a connection and never answers its handshake: a
//! call that opens quickly gives it up within the connect timeout as
//! unreached (no byte of the request went out), and calls waiting on that
//! open fail with it; an ordinary call keeps its whole deadline, and a
//! call's own short deadline fails no one else.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use oss_transport::client::{CallError, Client, ClientConfig, PeerId};
use oss_transport::stream::TaskId;

use crate::wire::support::*;

fn client(connections_per_peer: usize) -> Client {
    Client::new(
        ClientConfig {
            connections_per_peer,
            connect_timeout: Duration::from_millis(300),
            ..ClientConfig::default()
        },
        budget(),
    )
}

fn at(listener: &TcpListener) -> PeerId {
    PeerId {
        address: listener.local_addr().unwrap(),
        ephemeral_id: None,
        zone: None,
    }
}

#[test]
fn a_peer_that_accepts_and_never_answers_is_unreached_within_the_connect_timeout() {
    // Listening, never accepting: the kernel completes the connect.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = client(4);
    let started = Instant::now();
    let failed = client.call_opening_quickly(
        &at(&listener),
        call("test:echo", false, 5_000),
        Duration::MAX,
        |_| Ok(()),
    );
    let took = started.elapsed();
    assert!(matches!(failed, Err(CallError::Unreached)), "{failed:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(client.sockets(), 0);
}

#[test]
fn a_shorter_open_bound_asked_is_kept_within_the_connect_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        ClientConfig {
            connect_timeout: Duration::from_secs(3),
            ..ClientConfig::default()
        },
        budget(),
    );
    let started = Instant::now();
    let failed = client.call_opening_quickly(
        &at(&listener),
        call("test:echo", false, 5_000),
        Duration::from_millis(200),
        |_| Ok(()),
    );
    let took = started.elapsed();
    assert!(matches!(failed, Err(CallError::Unreached)), "{failed:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn an_ordinary_call_gives_the_handshake_its_whole_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = client(4);
    let started = Instant::now();
    let failed = client.call(&at(&listener), call("test:echo", false, 700), |_| Ok(()));
    assert!(matches!(failed, Err(CallError::Unreached)), "{failed:?}");
    assert!(started.elapsed() >= Duration::from_millis(600));
}

#[test]
fn calls_waiting_on_an_open_to_such_a_peer_fail_with_it_not_one_connect_timeout_each() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = client(1);
    let peer = at(&listener);
    let started = Instant::now();
    let failed: Vec<_> = thread::scope(|s| {
        let calls: Vec<_> = (0..6)
            .map(|_| {
                s.spawn(|| {
                    client.call_opening_quickly(
                        &peer,
                        call("test:echo", false, 5_000),
                        Duration::MAX,
                        |_| Ok(()),
                    )
                })
            })
            .collect();
        calls.into_iter().map(|c| c.join().unwrap()).collect()
    });
    let took = started.elapsed();
    assert!(
        failed
            .iter()
            .all(|f| matches!(f, Err(CallError::Unreached))),
        "{failed:?}"
    );
    // One open waited out; six in turn would take 1.8 s.
    assert!(took < Duration::from_millis(1_200), "{took:?}");
}

// Forwards each connection to `to` after holding it `hold`: a live peer
// slow to handshake.
fn slow_front(to: std::net::SocketAddr, hold: Duration) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let front = listener.try_clone().unwrap();
    thread::spawn(move || {
        for caller in front.incoming() {
            let Ok(caller) = caller else { return };
            thread::spawn(move || {
                thread::sleep(hold);
                let Ok(node) = TcpStream::connect(to) else {
                    return;
                };
                let (c2, n2) = (caller.try_clone().unwrap(), node.try_clone().unwrap());
                thread::spawn(move || pipe(caller, n2));
                pipe(node, c2);
            });
        }
    });
    listener
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let mut buf = [0_u8; 16 << 10];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 || to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Write);
}

#[test]
fn a_call_out_of_time_on_a_slow_live_peer_fails_alone_and_a_patient_one_gets_through() {
    let budget = budget();
    let server = serve(config(), &budget, handlers(vec![]));
    let front = slow_front(server.address(), Duration::from_millis(400));
    let client = client(1);
    let peer = at(&front);
    let (short, patient) = thread::scope(|s| {
        let short =
            s.spawn(|| client.call(&peer, call("test:echo", false, 150), |o| o.bytes(b"x")));
        thread::sleep(Duration::from_millis(20));
        let patient = s.spawn(|| {
            client.call(&peer, call("test:echo", false, 3_000), |o| {
                TaskId::EMPTY.write(o)?;
                o.bytes(b"x")
            })
        });
        (short.join().unwrap(), patient.join().unwrap())
    });
    assert!(short.is_err(), "{short:?}");
    assert!(patient.is_ok(), "{patient:?}");
}

#[test]
fn with_several_opens_running_a_waiting_call_opens_none_after_one_failed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        ClientConfig {
            connections_per_peer: 4,
            connect_timeout: Duration::from_millis(500),
            ..ClientConfig::default()
        },
        budget(),
    );
    let peer = at(&listener);
    let started = Instant::now();
    let failed: Vec<_> = thread::scope(|s| {
        let calls: Vec<_> = (0..12)
            .map(|_| {
                s.spawn(|| {
                    client.call_opening_quickly(
                        &peer,
                        call("test:echo", false, 5_000),
                        Duration::MAX,
                        |_| Ok(()),
                    )
                })
            })
            .collect();
        calls.into_iter().map(|c| c.join().unwrap()).collect()
    });
    let took = started.elapsed();
    assert!(
        failed
            .iter()
            .all(|f| matches!(f, Err(CallError::Unreached))),
        "{failed:?}"
    );
    // One round of opens; a waiter opening after the first failed would
    // take a second.
    assert!(took < Duration::from_millis(900), "{took:?}");
}
