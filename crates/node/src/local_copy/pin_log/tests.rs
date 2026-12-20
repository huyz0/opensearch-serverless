//! docs/specs/ebs-copy-confirm AC-21: the pin log's frames and payloads.

use std::sync::Arc;

use oss_cluster::pins::{CommitKey, Files, ShardPins};

use super::codec::{
    MAX_FRAME, Parsed, VERSION, frame, op_payload, parse, read_frame, shard_payload,
    shard_payload_v1,
};
use super::{LogState, Op, PinFiles};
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
        Op::Apply(key(4, 7), Files::Claim(None), runs.clone()),
        Op::Apply(key(4, 7), Files::Claim(Some(key(1, 6))), Vec::new()),
        Op::Release(u64::MAX),
        Op::Restore(key(3, 9), runs.clone()),
        Op::Restore(key(3, 9), Vec::new()),
        Op::Claimed(key(4, 7)),
    ] {
        assert_eq!(reread(&framed(&op)), Some(Parsed::Op(op)));
    }
    for on_disks in [false, true] {
        let mut out = Vec::new();
        frame(&mut out, |p| shard_payload(p, "idx/3", None, on_disks)).unwrap();
        assert_eq!(
            reread(&out),
            Some(Parsed::Shard("idx/3".to_owned(), None, on_disks))
        );
        out.clear();
        frame(&mut out, |p| {
            shard_payload(p, "idx/3", Some("logs"), on_disks)
        })
        .unwrap();
        assert_eq!(
            reread(&out),
            Some(Parsed::Shard(
                "idx/3".to_owned(),
                Some("logs".to_owned()),
                on_disks
            ))
        );
    }
}

// docs/specs/ebs-accept EA-vi design P
#[test]
fn an_older_builds_shard_frames_read_as_hybrid_shards() {
    let mut out = Vec::new();
    frame(&mut out, |p| shard_payload_v1(p, "idx/3", None)).unwrap();
    assert_eq!(
        reread(&out),
        Some(Parsed::Shard("idx/3".to_owned(), None, false))
    );
    out.clear();
    frame(&mut out, |p| shard_payload_v1(p, "idx/3", Some("logs"))).unwrap();
    assert_eq!(
        reread(&out),
        Some(Parsed::Shard(
            "idx/3".to_owned(),
            Some("logs".to_owned()),
            false
        ))
    );
}

/// A shard frame of this format with its version byte set to `version`.
fn versioned(version: u8) -> Vec<u8> {
    let mut payload = Vec::new();
    assert!(shard_payload(&mut payload, "idx/3", Some("logs"), true));
    // The tag, then the four bytes of the magic, then the version.
    payload[5] = version;
    payload
}

// docs/specs/ebs-accept EA-vi design P
#[test]
fn a_later_format_is_told_apart_and_a_bad_magic_or_earlier_version_refused() {
    let later = VERSION.checked_add(1).unwrap();
    assert_eq!(
        parse(&versioned(later), &mut intern),
        Some(Parsed::Later(later))
    );
    assert_eq!(parse(&versioned(1), &mut intern), None);
    // Format 2, written before claims, reads as it did.
    assert_eq!(
        parse(&versioned(2), &mut intern),
        Some(Parsed::Shard(
            "idx/3".to_owned(),
            Some("logs".to_owned()),
            true
        ))
    );
    let mut bad = versioned(VERSION);
    bad[1] ^= 1;
    assert_eq!(parse(&bad, &mut intern), None);
    let mut mode = versioned(VERSION);
    mode[6] = 2;
    assert_eq!(parse(&mode, &mut intern), None);
}

// docs/specs/ebs-accept EA-vi design P
#[test]
fn a_log_of_a_later_format_stops_the_replay_and_is_left_as_it_is() {
    let dir = oss_testkit::TempDir::new("pin-log-later");
    let files = PinFiles::new(dir.path().join("pins.v2")).unwrap();
    let path = files.path("idx/3");
    let mut bytes = Vec::new();
    let payload = versioned(VERSION.checked_add(1).unwrap());
    frame(&mut bytes, |p| {
        p.extend_from_slice(&payload);
        true
    })
    .unwrap();
    std::fs::write(&path, &bytes).unwrap();
    assert!(files.replay().is_err());
    // A test compares a small file whole.
    #[allow(clippy::disallowed_methods)]
    let after = std::fs::read(&path).unwrap();
    assert_eq!(after, bytes, "left as it was");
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
            2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0,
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
    let files = PinFiles::new(dir.path().join("pins.v2")).unwrap();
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
    assert!(
        frame(&mut out, |p| shard_payload(
            p,
            &"s".repeat(70_000),
            None,
            false
        ))
        .is_err()
    );
    assert_eq!(out, vec![7u8], "nothing appended");
}

// docs/specs/metadata-on-state AC-51
#[test]
fn a_rewritten_log_replays_which_set_is_the_claim() {
    let dir = oss_testkit::TempDir::new("pin-log-claim");
    let files = PinFiles::new(dir.path().join("pins.v2")).unwrap();
    let mut pins: ShardPins<Run> = ShardPins::new();
    pins.apply(key(1, 4), Files::Whole, &[run("seg/a", 0, 10)]);
    pins.apply(key(2, 5), Files::Over(key(1, 4)), &[run("seg/b", 0, 10)]);
    pins.apply(key(9, 5), Files::Claim(Some(key(1, 4))), &[]);
    assert_eq!(pins.claim_at(5), Some(key(9, 5)));
    let mut state = LogState::default();
    files
        .rewrite(("i/0", Some("logs"), true), &mut state, &pins)
        .unwrap();
    let replayed = files.replay().unwrap();
    let (_, _, _, back, _) = &replayed.shards[0];
    assert_eq!(back.claim_at(5), Some(key(9, 5)));
    assert_eq!(back.pinned(), pins.pinned());
    assert_eq!(back.sets(), pins.sets());
}
