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
