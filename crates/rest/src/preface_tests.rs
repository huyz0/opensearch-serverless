//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use std::io::Write;

const KEY: &str = "sek";

fn field(out: &mut Vec<u8>, kind: u8, value: &[u8]) {
    out.push(kind);
    out.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
    out.extend_from_slice(value);
}

/// A preface as the edge writes it: IPv4 203.0.113.7:4242, then `fields`.
fn preface(fields: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(&[PROXY, TCP4, 0, 0]);
    out.extend_from_slice(&[203, 0, 113, 7, 0, 0, 0, 0]);
    out.extend_from_slice(&4242u16.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    for (kind, value) in fields {
        field(&mut out, *kind, value);
    }
    let len = u16::try_from(out.len() - 16).unwrap();
    out[14..16].copy_from_slice(&len.to_be_bytes());
    out
}

fn start(bytes: &[u8]) -> io::Result<Start> {
    read(&mut &bytes[..], &TrustedSecret::new(KEY))
}

// docs/specs/security-parity AC-15
#[test]
fn a_vouched_preface_gives_the_address_subject_and_transport() {
    let p = preface(&[(SECRET, b"sek"), (SUBJECT, b"alice"), (TRANSPORT, &[4])]);
    let got = start(&p).expect("vouched");
    assert_eq!(
        got,
        Start::Vouched(EdgeFacts {
            addr: "203.0.113.7:4242".parse().unwrap(),
            subject: Some("alice".into()),
            subject_dn: false,
            transport: Transport::Grpc,
        })
    );
    let bare = preface(&[(TRANSPORT, &[1]), (SECRET, b"sek")]);
    let Start::Vouched(facts) = start(&bare).expect("vouched") else {
        panic!("no facts");
    };
    assert_eq!(
        (facts.subject, facts.transport),
        (None, Transport::Passthrough)
    );
}

// docs/specs/security-parity AC-15
#[test]
fn an_ipv6_preface_gives_its_address() {
    let mut p = SIGNATURE.to_vec();
    p.extend_from_slice(&[PROXY, TCP6, 0, 0]);
    let mut v6 = [0u8; 16];
    v6[0] = 0x20;
    v6[1] = 0x01;
    v6[15] = 1;
    p.extend_from_slice(&v6);
    p.extend_from_slice(&[0; 16]);
    p.extend_from_slice(&443u16.to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    field(&mut p, SECRET, b"sek");
    field(&mut p, TRANSPORT, &[3]);
    let len = u16::try_from(p.len() - 16).unwrap();
    p[14..16].copy_from_slice(&len.to_be_bytes());
    let Start::Vouched(facts) = start(&p).expect("vouched") else {
        panic!("no facts");
    };
    assert_eq!(facts.addr, "[2001::1]:443".parse().unwrap());
    assert_eq!(facts.transport, Transport::H3);
}

// docs/specs/security-parity AC-15
#[test]
fn http_bytes_are_handed_back_as_read() {
    for raw in [
        &b"GET / HTTP/1.1\r\nHost: a\r\n\r\n"[..],
        b"\r\n\r\nGET / HTTP/1.1\r\n",
        b"G",
    ] {
        let Start::Plain(back) = start(raw).expect("plain") else {
            panic!("not a preface");
        };
        assert!(raw.starts_with(&back) && !back.is_empty(), "{back:?}");
        assert!(back.len() <= 16);
    }
}

// docs/specs/security-parity AC-15
#[test]
fn a_preface_the_secret_does_not_vouch_for_closes_the_connection() {
    let refused = [
        preface(&[(TRANSPORT, &[2])]),
        preface(&[(SECRET, b"guess"), (TRANSPORT, &[2])]),
        preface(&[(SECRET, b"se"), (TRANSPORT, &[2])]),
        preface(&[(SECRET, b"sek"), (SECRET, b"sek"), (TRANSPORT, &[2])]),
        preface(&[
            (SECRET, b"sek"),
            (SUBJECT, b"a"),
            (SUBJECT, b"b"),
            (TRANSPORT, &[2]),
        ]),
        preface(&[(SECRET, b"sek")]),
        preface(&[(SECRET, b"sek"), (TRANSPORT, &[9])]),
        preface(&[(SECRET, b"sek"), (TRANSPORT, &[2]), (SUBJECT, b"")]),
        preface(&[(SECRET, b"sek"), (TRANSPORT, &[2]), (SUBJECT, b"a\x07b")]),
        preface(&[(SECRET, b"sek"), (TRANSPORT, &[2]), (SUBJECT, &[b'a'; 129])]),
        preface(&[(SECRET, b"sek"), (TRANSPORT, &[2]), (SUBJECT, &[0xff])]),
    ];
    for p in refused {
        assert!(start(&p).is_err(), "{p:?}");
    }
    let mut local = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    local[12] = 0x20;
    assert!(start(&local).is_err(), "LOCAL command");
    let mut unknown = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    unknown[13] = 0x12;
    assert!(start(&unknown).is_err(), "UDP family");
    let mut long = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    long[14..16].copy_from_slice(&1100u16.to_be_bytes());
    assert!(start(&long).is_err(), "past the bound");
    let mut short = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    short.truncate(short.len() - 1);
    assert!(start(&short).is_err(), "cut short");
    assert!(start(&SIGNATURE[..5]).is_err(), "ends inside the signature");
    let mut field_past_end = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    let n = field_past_end.len();
    field_past_end[n - 2] = 9;
    assert!(start(&field_past_end).is_err(), "a field past the end");
}

// docs/specs/security-parity AC-37
#[test]
fn a_whole_dn_is_read_from_its_own_field_up_to_its_bound() {
    let dn = "CN=alice,O=Acme";
    let p = preface(&[
        (SECRET, b"sek"),
        (SUBJECT_DN, dn.as_bytes()),
        (TRANSPORT, &[2]),
    ]);
    match start(&p) {
        Ok(Start::Vouched(facts)) => {
            assert_eq!(facts.subject.as_deref(), Some(dn));
            assert!(facts.subject_dn);
        }
        other => panic!("{other:?}"),
    }
    let longest = "x".repeat(MAX_SUBJECT_DN);
    let p = preface(&[
        (SECRET, b"sek"),
        (SUBJECT_DN, longest.as_bytes()),
        (TRANSPORT, &[2]),
    ]);
    assert!(
        matches!(start(&p), Ok(Start::Vouched(f)) if f.subject.as_deref().map(str::len) == Some(512))
    );
    let over = "x".repeat(MAX_SUBJECT_DN + 1);
    let p = preface(&[
        (SECRET, b"sek"),
        (SUBJECT_DN, over.as_bytes()),
        (TRANSPORT, &[2]),
    ]);
    assert!(start(&p).is_err(), "a DN over 512 bytes");
    let both = preface(&[
        (SECRET, b"sek"),
        (SUBJECT, b"alice"),
        (SUBJECT_DN, dn.as_bytes()),
        (TRANSPORT, &[2]),
    ]);
    assert!(start(&both).is_err(), "a name and a DN together");
}

#[test]
fn unknown_fields_are_skipped() {
    let p = preface(&[(SECRET, b"sek"), (0x04, b"crc"), (TRANSPORT, &[2])]);
    assert!(matches!(start(&p), Ok(Start::Vouched(_))));
}

// docs/specs/security-parity AC-15: the bound is the whole preface, 1,024 bytes (AC-37) and not one more.
#[test]
fn a_preface_of_exactly_the_bound_is_read_and_one_byte_more_is_not() {
    let fixed = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]).len();
    let pad = vec![b'x'; MAX_PREFACE - fixed - 3];
    let full = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2]), (0x04, &pad)]);
    assert_eq!(full.len(), MAX_PREFACE);
    assert!(matches!(start(&full), Ok(Start::Vouched(_))));
    let pad = vec![b'x'; MAX_PREFACE - fixed - 2];
    let over = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2]), (0x04, &pad)]);
    assert_eq!(
        start(&over).err().map(|e| e.kind()),
        Some(io::ErrorKind::InvalidData)
    );
}

/// A connected pair: the server's end, and the client's.
fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    (listener.accept().unwrap().0, client)
}

fn limits(shutdown: &std::sync::atomic::AtomicBool) -> Limits<'_> {
    Limits {
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
        poll: std::time::Duration::from_millis(10),
        shutdown,
    }
}

// docs/specs/security-parity AC-15: a quiet poll is waited past; any other error ends the read.
#[test]
fn a_poll_that_times_out_waits_on_and_a_reset_ends_the_read_at_once() {
    let off = std::sync::atomic::AtomicBool::new(false);
    let (server, mut client) = pair();
    let bytes = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    let writer = std::thread::spawn(move || {
        client.write_all(&bytes[..10]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        client.write_all(&bytes[10..]).unwrap();
        client
    });
    let got = begin(&server, Some(&TrustedSecret::new(KEY)), limits(&off));
    assert!(matches!(got, Ok((Some(_), _))), "{got:?}");
    drop(writer.join());
    // A client that closes with bytes it never read resets the connection.
    let (mut server, client) = pair();
    server.write_all(b"unread").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    drop(client);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let t = std::time::Instant::now();
    let got = begin(&server, Some(&TrustedSecret::new(KEY)), limits(&off));
    assert_eq!(
        got.err().map(|e| e.kind()),
        Some(io::ErrorKind::ConnectionReset)
    );
    assert!(
        t.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        t.elapsed()
    );
}

/// A reader that is interrupted before every read, as a signal can do.
struct Interrupting<'a> {
    bytes: &'a [u8],
    interrupt: bool,
}

impl Read for Interrupting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.interrupt = !self.interrupt;
        if self.interrupt {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.bytes.read(buf)
    }
}

// docs/specs/security-parity AC-15: an interrupted read is read again, not a closed connection.
#[test]
fn an_interrupted_read_is_retried() {
    let p = preface(&[(SECRET, b"sek"), (TRANSPORT, &[2])]);
    let mut src = Interrupting {
        bytes: &p,
        interrupt: false,
    };
    assert!(matches!(
        read(&mut src, &TrustedSecret::new(KEY)),
        Ok(Start::Vouched(_))
    ));
}

// docs/specs/security-parity AC-15: the guard reads the facts a request's connection carries.
#[test]
fn a_guard_reads_the_address_subject_and_transport_of_its_connection() {
    let facts = EdgeFacts {
        addr: "203.0.113.7:4242".parse().unwrap(),
        subject: Some("alice".into()),
        subject_dn: false,
        transport: Transport::H3,
    };
    let head = crate::head::Head::new(8);
    let admission = |facts| crate::guard::Admission {
        method: None,
        path: "/",
        authorization: None,
        facts,
        tenant: crate::tenant::RequestedTenant::Absent,
        query: "",
        proxy: None,
        head: &head,
        buf: &[],
        url_token: None,
    };
    let vouched = admission(Some(&facts));
    assert_eq!(vouched.subject(), Some("alice"));
    assert!(!vouched.subject_is_dn());
    let dn_facts = EdgeFacts {
        subject: Some("CN=alice".into()),
        subject_dn: true,
        ..facts.clone()
    };
    assert!(admission(Some(&dn_facts)).subject_is_dn());
    let no_name = EdgeFacts {
        subject: None,
        subject_dn: true,
        ..facts.clone()
    };
    assert!(!admission(Some(&no_name)).subject_is_dn());
    assert_eq!(vouched.transport(), Some(Transport::H3));
    assert_eq!(vouched.remote_address(), Some(facts.addr));
    let plain = admission(None);
    assert!(!plain.subject_is_dn());
    assert_eq!(
        (plain.subject(), plain.transport(), plain.remote_address()),
        (None, None, None)
    );
}
