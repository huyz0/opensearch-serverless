//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: small offsets, lengths and instants in tests.
#![allow(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ServerConnection};

use super::*;
use crate::config::{Pems, build};
use crate::test_certs::Ca;

const BYTES: usize = 16 << 20;
const CHUNK: usize = 64 << 10;
/// A read that waits this long means bytes were lost.
const STUCK: Duration = Duration::from_secs(20);

fn pems(ca: &Ca, cn: &str) -> Pems {
    let leaf = ca.leaf(cn, "Test", true);
    Pems {
        certificate: leaf.certificate.into_bytes(),
        key: leaf.key.into_bytes(),
        trusted_cas: ca.pem.clone().into_bytes(),
    }
}

/// A handshaken pair: (accepted side, connecting side).
fn pair() -> ((TlsRead, TlsWrite), (TlsRead, TlsWrite)) {
    let ca = Ca::new("test ca");
    let server = build(&pems(&ca, "server"), true).unwrap().server;
    let client = build(&pems(&ca, "client"), true).unwrap().client;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let accepted = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut tls = Connection::Server(ServerConnection::new(server).unwrap());
        handshake(&mut tls, &stream, deadline).unwrap();
        stream.set_read_timeout(Some(STUCK)).unwrap();
        stream.set_write_timeout(Some(STUCK)).unwrap();
        halves(tls, &stream).unwrap()
    });
    let stream = TcpStream::connect(address).unwrap();
    let name = ServerName::IpAddress(address.ip().into());
    let mut tls = Connection::Client(ClientConnection::new(client, name).unwrap());
    handshake(&mut tls, &stream, deadline).unwrap();
    stream.set_read_timeout(Some(STUCK)).unwrap();
    stream.set_write_timeout(Some(STUCK)).unwrap();
    let connected = halves(tls, &stream).unwrap();
    (accepted.join().unwrap(), connected)
}

fn byte(at: usize) -> u8 {
    u8::try_from(at % 251).unwrap()
}

/// Writes the pattern, asking for new keys halfway when `update` is set.
fn send(mut w: TlsWrite, update: bool) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = vec![0u8; CHUNK];
        let mut at = 0;
        while at < BYTES {
            for (i, b) in chunk.iter_mut().enumerate() {
                *b = byte(at + i);
            }
            if update && at == BYTES / 2 {
                w.refresh_keys().unwrap();
            }
            w.write_all(&chunk).unwrap();
            at += CHUNK;
        }
        w.flush().unwrap();
    })
}

fn receive(mut r: TlsRead) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = vec![0u8; 50_000];
        let mut at = 0;
        while at < BYTES {
            let n = r.read(&mut buf).unwrap();
            assert!(n > 0, "closed at {at}");
            for (i, b) in buf[..n].iter().enumerate() {
                assert_eq!(*b, byte(at + i), "at {}", at + i);
            }
            at += n;
        }
    })
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn both_sides_write_sixteen_mib_at_once_through_a_key_update() {
    let ((sr, sw), (cr, cw)) = pair();
    let threads = [receive(sr), receive(cr), send(sw, true), send(cw, true)];
    for t in threads {
        t.join().unwrap();
    }
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn a_clean_close_reads_as_the_end() {
    let ((mut sr, _sw), (_cr, cw)) = pair();
    {
        let mut tls = locked(&cw.shared.tls).unwrap();
        tls.send_close_notify();
    }
    cw.shared.flush_records(&mut Vec::new()).unwrap();
    drop(cw);
    let mut buf = [0u8; 16];
    assert_eq!(sr.read(&mut buf).unwrap(), 0);
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn bytes_already_read_count_as_readable() {
    let ((mut sr, _sw), (_cr, mut cw)) = pair();
    cw.write_all(b"first").unwrap();
    cw.write_all(b"second").unwrap();
    // Both records arrive before the first read takes one of them.
    thread::sleep(Duration::from_millis(200));
    assert!(!sr.buffered() || sr.start < sr.end, "nothing read yet");
    let mut buf = [0u8; 5];
    sr.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"first");
    assert!(
        sr.buffered(),
        "the second record is held, not on the socket"
    );
    let mut rest = [0u8; 6];
    sr.read_exact(&mut rest).unwrap();
    assert_eq!(&rest, b"second");
    assert!(!sr.buffered());
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn a_record_that_does_not_decrypt_is_refused_and_the_reader_sends_the_alert_itself() {
    let ((accepted_read, _accepted_write), (mut connected_read, _connected_write)) = pair();
    let mut socket = accepted_read.socket.try_clone().unwrap();
    // An application-data record of 32 bytes no key sealed.
    let mut forged = vec![0x17, 0x03, 0x03, 0x00, 0x20];
    forged.extend_from_slice(&[0x5a; 32]);
    socket.write_all(&forged).unwrap();
    let mut buf = [0u8; 8];
    let refused = connected_read.read(&mut buf).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::InvalidData, "{refused}");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut alert = [0u8; 1];
    assert_eq!(
        socket.peek(&mut alert).unwrap(),
        1,
        "the reader wrote the alert with no write of its own"
    );
    assert_eq!(
        alert[0], 0x17,
        "an encrypted alert is an application-data record"
    );
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn a_close_without_a_close_notify_is_an_error_not_the_end() {
    let ((accepted_read, mut accepted_write), (mut connected_read, _connected_write)) = pair();
    accepted_write.write_all(b"x").unwrap();
    accepted_read
        .socket
        .shutdown(std::net::Shutdown::Both)
        .unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(connected_read.read(&mut buf).unwrap(), 1);
    let end = connected_read.read(&mut buf).unwrap_err();
    assert_eq!(end.kind(), io::ErrorKind::UnexpectedEof);
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn raw_bytes_not_yet_given_to_the_session_count_as_readable() {
    let (_, (mut connected_read, _)) = pair();
    assert!(!connected_read.buffered());
    (connected_read.start, connected_read.end) = (0, 5);
    assert!(connected_read.buffered());
}

fn server_session() -> Connection {
    let ca = Ca::new("test ca");
    let server = build(&pems(&ca, "server"), true).unwrap().server;
    Connection::Server(ServerConnection::new(server).unwrap())
}

/// The first bytes a client sends: its hello.
fn client_hello() -> Vec<u8> {
    let ca = Ca::new("test ca");
    let client = build(&pems(&ca, "client"), true).unwrap().client;
    let name = ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
    let mut tls = ClientConnection::new(client, name).unwrap();
    let mut hello = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut hello).unwrap();
    }
    hello
}

/// A handshake by the accepting side against a peer that sends `sent` and then
/// closes (`close`) or stalls.
fn handshake_against(sent: Vec<u8>, close: bool) -> (io::Error, Duration) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(&sent).unwrap();
        if close {
            drop(stream);
        } else {
            thread::sleep(Duration::from_secs(3));
        }
    });
    let (stream, _) = listener.accept().unwrap();
    let mut tls = server_session();
    let start = Instant::now();
    let error = handshake(&mut tls, &stream, start + Duration::from_millis(800)).unwrap_err();
    let took = start.elapsed();
    drop(stream);
    peer.join().unwrap();
    (error, took)
}

// docs/specs/stock-transport-tls AC-2
#[test]
fn a_peer_that_closes_in_the_handshake_ends_it_at_once_and_one_that_stalls_at_the_deadline() {
    let (closed, took) = handshake_against(Vec::new(), true);
    assert_eq!(closed.kind(), io::ErrorKind::UnexpectedEof, "{closed}");
    assert!(took < Duration::from_millis(500), "{took:?}");
    let hello = client_hello();
    let half = hello[..hello.len() / 2].to_vec();
    let (stalled, took) = handshake_against(half, false);
    assert_eq!(stalled.kind(), io::ErrorKind::TimedOut, "{stalled}");
    assert!(took >= Duration::from_millis(700), "{took:?}");
}

// docs/specs/stock-transport-tls AC-6
#[test]
fn the_pems_print_their_sizes_and_never_the_key() {
    let ca = Ca::new("test ca");
    let p = pems(&ca, "node");
    let shown = format!("{p:?}");
    assert!(shown.starts_with("Pems {"), "{shown}");
    assert!(shown.contains("(hidden)"), "{shown}");
    assert!(!shown.contains("PRIVATE"), "{shown}");
    assert!(shown.contains(&format!("certificate_bytes: {}", p.certificate.len())));
}

// docs/specs/stock-transport-tls AC-6
#[test]
fn a_member_security_prints_its_node_names_and_no_key() {
    let ca = Ca::new("test ca");
    let tls = crate::StockTls::new(&crate::TlsSettings {
        pems: pems(&ca, "node"),
        nodes_dn: vec!["CN=node-*".to_owned()],
        node_oid: crate::DEFAULT_NODE_OID.to_owned(),
        verify_hostname: true,
        cluster: "c".to_owned(),
    })
    .unwrap();
    let shown = format!("{tls:?}");
    assert!(shown.starts_with("StockTls {"), "{shown}");
    assert!(shown.contains("nodes: NodeNames"), "{shown}");
    assert!(!shown.contains("PRIVATE"), "{shown}");
}
