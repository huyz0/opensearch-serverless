//! A socket whose call timed out after its request was sent is not reused
//! (docs/specs/host-loss-writes AC-8): the peer behind it may be gone with
//! the socket still open, so the next call opens a fresh one, and the old
//! socket closes once the calls already on it end.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};

use crate::wire::fake_peer::{answer, client, expect, handshakes, hold_until_closed, request_id};
use crate::wire::support::budget;

type Script = Box<dyn FnOnce(TcpStream) + Send>;

/// Serves one connection with each of `scripts`, in the order they are
/// accepted.
fn fake_many(scripts: Vec<Script>) -> PeerId {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for script in scripts {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            thread::spawn(move || script(stream));
        }
    });
    PeerId {
        address,
        ephemeral_id: None,
        zone: None,
    }
}

/// Holds the socket until the client closes it, then says so on `closed`.
fn hold_then_tell(stream: &mut TcpStream, closed: &Sender<()>) {
    hold_until_closed(stream);
    let _ = closed.send(());
}

fn echo_call(deadline: Duration) -> Call<'static> {
    Call {
        action: "test:echo",
        headers: &[],
        compress: false,
        deadline: Instant::now() + deadline,
    }
}

/// A peer that took the request and went quiet: the call given up ends as
/// a timeout, the next call goes out on a fresh socket and is answered, and
/// the quiet socket is closed.
#[test]
fn a_socket_whose_call_timed_out_is_not_reused() {
    for give_up in [true, false] {
        let (closed, was_closed) = channel();
        let peer = fake_many(vec![
            Box::new(move |mut s| {
                handshakes(&mut s);
                let _ = expect(&mut s, "test:echo");
                hold_then_tell(&mut s, &closed);
            }),
            Box::new(|mut s| {
                handshakes(&mut s);
                let id = request_id(&mut s);
                answer(&mut s, id, false, |o| o.bytes(b"ok"));
                hold_until_closed(&mut s);
            }),
        ]);
        let client = client();
        // Given up at the first check, or waited out to a short deadline.
        let deadline = if give_up { 3_000 } else { 300 };
        assert!(matches!(
            client.call_until(
                &peer,
                echo_call(Duration::from_millis(deadline)),
                &|| give_up,
                |o| o.bytes(b"x")
            ),
            Err(CallError::Timeout)
        ));
        let started = Instant::now();
        let answered = client
            .call(&peer, echo_call(Duration::from_secs(3)), |o| o.bytes(b"x"))
            .map(|a| a.message().to_vec());
        assert_eq!(answered.unwrap(), b"ok");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            was_closed.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the quiet socket is closed"
        );
        sockets_fall_to(&client, 1);
    }
}

/// Waits up to two seconds for the client's open sockets to fall to
/// `count`: a closed socket's reader thread ends and gives its count back.
fn sockets_fall_to(client: &Client, count: usize) {
    let until = Instant::now() + Duration::from_secs(2);
    while client.sockets() != count && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(client.sockets(), count);
}

/// A client with one socket a peer, so two calls share it.
fn one_socket_client() -> Client {
    Client::new(
        ClientConfig {
            max_frame_bytes: 4096,
            connections_per_peer: 1,
            ..ClientConfig::default()
        },
        budget(),
    )
}

/// A peer that reads a long call, tells `read_long`, reads a short call,
/// then runs `rest` with the long call's id.
fn two_calls(
    read_long: Sender<()>,
    rest: impl FnOnce(&mut TcpStream, i64) + Send + 'static,
) -> PeerId {
    fake_many(vec![Box::new(move |mut s| {
        handshakes(&mut s);
        let long = request_id(&mut s);
        let _ = read_long.send(());
        let _short = request_id(&mut s);
        rest(&mut s, long);
    })])
}

/// A timeout on a socket shared with another call leaves that call's
/// answer to arrive, and the socket closes once it has.
#[test]
fn a_timed_out_socket_still_answers_the_calls_already_on_it() {
    let (closed, was_closed) = channel();
    let (read_long, long_read) = channel();
    let peer = two_calls(read_long, move |s, long| {
        // The short call times out meanwhile.
        thread::sleep(Duration::from_millis(600));
        answer(s, long, false, |o| o.bytes(b"long"));
        hold_then_tell(s, &closed);
    });
    let client = one_socket_client();
    thread::scope(|scope| {
        let long = scope.spawn(|| {
            client
                .call(&peer, echo_call(Duration::from_secs(3)), |o| o.bytes(b"x"))
                .map(|a| a.message().to_vec())
        });
        long_read.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            client.call(&peer, echo_call(Duration::from_millis(300)), |o| o
                .bytes(b"x")),
            Err(CallError::Timeout)
        ));
        assert_eq!(long.join().unwrap().unwrap(), b"long");
    });
    assert!(
        was_closed.recv_timeout(Duration::from_secs(2)).is_ok(),
        "the socket closes once its last call ends"
    );
    sockets_fall_to(&client, 0);
}

/// A peer judged dead still has the calls on its retired socket ended at
/// once, not at their deadlines.
#[test]
fn closing_a_dead_peer_reaches_its_retired_socket() {
    let (read_long, long_read) = channel();
    let peer = two_calls(read_long, |s, _| hold_until_closed(s));
    let client = one_socket_client();
    thread::scope(|scope| {
        let started = Instant::now();
        let long = scope
            .spawn(|| client.call(&peer, echo_call(Duration::from_secs(4)), |o| o.bytes(b"x")));
        long_read.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            client.call(&peer, echo_call(Duration::from_millis(300)), |o| o
                .bytes(b"x")),
            Err(CallError::Timeout)
        ));
        client.close_peer(peer.address, "eph-1");
        assert!(matches!(long.join().unwrap(), Err(CallError::Io(_))));
        assert!(started.elapsed() < Duration::from_secs(2));
    });
    sockets_fall_to(&client, 0);
}

/// A pooled socket the peer closed after answering (an idle close) is not
/// written to: the next call goes out on a fresh socket and is answered.
#[test]
fn a_socket_the_peer_closed_is_left_for_a_fresh_one() {
    let peer = fake_many(vec![
        Box::new(|mut s| {
            handshakes(&mut s);
            let id = request_id(&mut s);
            answer(&mut s, id, false, |o| o.bytes(b"first"));
        }),
        Box::new(|mut s| {
            handshakes(&mut s);
            let id = request_id(&mut s);
            answer(&mut s, id, false, |o| o.bytes(b"again"));
            hold_until_closed(&mut s);
        }),
    ]);
    let client = client();
    for expected in [&b"first"[..], b"again"] {
        let answered = client
            .call(&peer, echo_call(Duration::from_secs(3)), |o| o.bytes(b"x"))
            .map(|a| a.message().to_vec());
        assert_eq!(answered.unwrap(), expected);
        // The first socket's end reaches this side meanwhile.
        thread::sleep(Duration::from_millis(50));
    }
}
