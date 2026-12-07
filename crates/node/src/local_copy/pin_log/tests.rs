//! docs/specs/ebs-copy-confirm AC-21: the pin log's frames and payloads.

use std::sync::Arc;

use oss_cluster::pins::{CommitKey, Files};

use super::codec::{MAX_FRAME, Parsed, frame, op_payload, parse, read_frame, shard_payload};
use super::{Op, PinFiles};
use crate::local_copy::named::Run;

fn key(term: u64, generation: u64) -> CommitKey {
    CommitKey { term, generation }
}

fn run(key: &str, offset: u64, len: u64) -> Run {
    (Arc::from(key), offset, len)
}

fn intern(key: &str) -> Arc<str> {
    Arc::from(key)
}

fn framed(op: &Op<Run>) -> Vec<u8> {
    let mut out = Vec::new();
    frame(&mut out, |p| op_payload(p, op)).unwrap();
    out
}

fn reread(bytes: &[u8]) -> Option<Parsed> {
    let mut payload = Vec::new();
    let len = read_frame(&mut &bytes[..], &mut payload).unwrap()?;
    assert_eq!(len, bytes.len() as u64);
    parse(&payload, &mut intern)
}

#[test]
fn ac21_every_op_and_the_shard_round_trip() {
    let runs = vec![run("seg/a", 0, 10), run(&"k".repeat(1_024), u64::MAX, 1)];
    for op in [
        Op::Apply(key(1, 5), Files::Whole, runs.clone()),
        Op::Apply(key(2, 7), Files::Over(key(1, 6)), Vec::new()),
        Op::Release(u64::MAX),
        Op::Restore(key(3, 9), runs.clone()),
        Op::Restore(key(3, 9), Vec::new()),
    ] {
        assert_eq!(reread(&framed(&op)), Some(Parsed::Op(op)));
    }
    let mut out = Vec::new();
    frame(&mut out, |p| shard_payload(p, "idx/3", None)).unwrap();
    assert_eq!(reread(&out), Some(Parsed::Shard("idx/3".to_owned(), None)));
    out.clear();
    frame(&mut out, |p| shard_payload(p, "idx/3", Some("logs"))).unwrap();
    assert_eq!(
        reread(&out),
        Some(Parsed::Shard("idx/3".to_owned(), Some("logs".to_owned())))
    );
}

#[test]
fn ac21_a_short_or_corrupt_frame_and_a_bad_payload_are_refused() {
    let bytes = framed(&Op::Apply(
        key(1, 5),
        Files::Whole,
        vec![run("seg/a", 0, 10)],
    ));
    for cut in 0..bytes.len() {
        assert_eq!(reread_none(&bytes[..cut]), None, "cut at {cut}");
    }
    for at in 0..bytes.len() {
        let mut flipped = bytes.clone();
        flipped[at] ^= 0x40;
        assert_eq!(reread_none(&flipped), None, "flipped at {at}");
    }
    // A length past the bound is refused before anything is read.
    let mut huge = Vec::new();
    huge.extend_from_slice(&u32::try_from(MAX_FRAME + 1).unwrap().to_le_bytes());
    huge.extend_from_slice(&[0; 4]);
    assert_eq!(reread_none(&huge), None);
    // Payloads that do not decode whole.
    for payload in [
        &[][..],
        &[9][..],
        &[3, 1, 2][..],
        &[3, 0, 0, 0, 0, 0, 0, 0, 0, 7][..],
        &[
            2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0,
        ][..],
    ] {
        assert_eq!(parse(payload, &mut intern), None, "{payload:?}");
    }
}

fn reread_none(bytes: &[u8]) -> Option<u64> {
    read_frame(&mut &bytes[..], &mut Vec::new()).unwrap()
}

#[test]
fn ac21_each_shard_has_its_own_log_name() {
    let dir = oss_testkit::TempDir::new("pin-log-names");
    let files = PinFiles::new(dir.path().join("pins")).unwrap();
    let (a, b) = (files.path("i/0"), files.path("i/1"));
    assert_ne!(a, b);
    let name = a.file_name().unwrap().to_str().unwrap();
    assert_eq!(name.len(), 64 + ".pins".len());
    assert!(
        name[..64]
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_eq!(
        files.path(&"x".repeat(10_000)).file_name().unwrap().len(),
        69
    );
}

#[test]
fn ac21_a_frame_past_its_bounds_is_refused_and_appends_nothing() {
    let mut out = vec![7u8];
    let long = run(&"k".repeat(usize::from(u16::MAX) + 1), 0, 1);
    assert!(
        frame(&mut out, |p| op_payload(
            p,
            &Op::Restore(key(1, 1), vec![long])
        ))
        .is_err()
    );
    // 600 runs of 1 KiB keys pass the frame bound.
    let many: Vec<Run> = (0..600)
        .map(|i| run(&format!("{}{i}", "k".repeat(1_000)), 0, 1))
        .collect();
    assert!(frame(&mut out, |p| op_payload(p, &Op::Restore(key(1, 1), many))).is_err());
    assert!(frame(&mut out, |p| shard_payload(p, &"s".repeat(70_000), None)).is_err());
    assert_eq!(out, vec![7u8], "nothing appended");
}
