use oss_blob::{BlobStore, Emulator, S3Op};
use oss_doc::mapping::json::parse;

use super::{Phase, Record, create, read, swap};

fn record() -> Record {
    Record {
        id: "m1".into(),
        source: "src".into(),
        source_uuid: "u1".into(),
        target: "dst".into(),
        query: Some(parse(br#"{"term":{"tenant":"a"}}"#).expect("json")),
        wait_for_signal: Some("go".into()),
        phase: Phase::Copying,
        reason: None,
        copied: 3,
        tail: 1,
        started_millis: 7,
        node: Some("node-1".into()),
        ephemeral: Some("e-1".into()),
        seal: Some(4),
        cancel_requested: true,
        signals: vec!["go".into(), "a \"quoted\" one".into()],
        attempts: 0,
        retry_at_millis: None,
        queued: true,
    }
}

#[test]
fn a_record_reads_back_as_written() {
    let r = record();
    assert_eq!(Record::parse(r.to_json().as_bytes()), Ok(r.clone()));
    let bare = Record {
        query: None,
        wait_for_signal: None,
        phase: Phase::Failed,
        reason: Some("a \"quoted\" reason".into()),
        node: None,
        ephemeral: None,
        seal: None,
        cancel_requested: false,
        signals: Vec::new(),
        attempts: 0,
        retry_at_millis: None,
        queued: false,
        ..r
    };
    assert_eq!(Record::parse(bare.to_json().as_bytes()), Ok(bare));
    assert!(Record::parse(br#"{"id":"m1"}"#).is_err());
    assert!(
        Record::parse(br#"{"id":"m","source":"s","source_uuid":"u","target":"t","phase":"lost"}"#)
            .is_err()
    );
}

#[test]
fn a_record_an_older_build_wrote_is_not_queued() {
    let older = br#"{"id":"m","source":"s","source_uuid":"u","target":"t","phase":"copying"}"#;
    assert!(!Record::parse(older).expect("parses").queued);
    let queued = Record::parse(record().to_json().as_bytes()).expect("parses");
    assert!(queued.queued, "the mark is written and read");
}

#[test]
fn only_one_create_of_an_id_wins_and_a_stale_swap_loses() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let first = create(&store, "base/", &r).expect("creates");
    assert!(first.is_some());
    assert_eq!(create(&store, "base/", &r), Ok(None), "the id is taken");
    let (back, generation) = read(&store, "base/", "m1").expect("reads").expect("exists");
    assert_eq!(back, r);
    let moved = Record {
        phase: Phase::CatchingUp,
        ..r.clone()
    };
    assert!(
        swap(&store, "base/", generation, &moved)
            .expect("swaps")
            .is_some()
    );
    assert_eq!(
        swap(&store, "base/", generation, &r),
        Ok(None),
        "a swap from the old generation loses"
    );
    assert_eq!(
        read(&store, "base/", "m1")
            .expect("reads")
            .map(|(r, _)| r.phase),
        Some(Phase::CatchingUp)
    );
    assert_eq!(read(&store, "base/", "m2"), Ok(None));
    assert_eq!(
        store.meter().count(S3Op::List),
        0,
        "a record is never listed"
    );
}

#[test]
fn only_cut_over_cancelled_and_failed_are_final() {
    assert!(!Phase::Copying.is_final() && !Phase::CatchingUp.is_final());
    assert!(Phase::CutOver.is_final() && Phase::Cancelled.is_final() && Phase::Failed.is_final());
}
