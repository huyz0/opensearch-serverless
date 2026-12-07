//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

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
    long[14..16].copy_from_slice(&600u16.to_be_bytes());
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

#[test]
fn unknown_fields_are_skipped() {
    let p = preface(&[(SECRET, b"sek"), (0x04, b"crc"), (TRANSPORT, &[2])]);
    assert!(matches!(start(&p), Ok(Start::Vouched(_))));
}
