use oss_blob::{BlobStore, Emulator};

use super::{end, entry_of, mark_final, never_ran, restore_entry, wait_again};
use crate::writer::migrate::bucket::{self, Entry, State};
use crate::writer::migrate::record::{self, Phase, Record};

const BASE: &str = "c/";
const BUCKETS: u32 = 4;

fn record() -> Record {
    Record {
        id: "m1".into(),
        source: "src".into(),
        source_uuid: "u1".into(),
        target: "dst".into(),
        query: None,
        wait_for_signal: None,
        phase: Phase::Copying,
        reason: None,
        copied: 0,
        tail: 0,
        started_millis: 7,
        node: Some("n1".into()),
        ephemeral: Some("e1".into()),
        seal: None,
        cancel_requested: false,
        signals: Vec::new(),
        attempts: 0,
        retry_at_millis: None,
        queued: true,
    }
}

/// A store holding `r` and its entry: the record's generation.
fn stored(store: &dyn BlobStore, r: &Record) -> u64 {
    let root = bucket::migrations(BASE);
    bucket::put(store, &root, BUCKETS, &entry_of(r)).expect("entry");
    record::create(store, BASE, r)
        .expect("create")
        .expect("new")
}

/// Run `id`'s entry, final or not.
fn entry(store: &dyn BlobStore, id: &str) -> Option<Entry> {
    let root = bucket::migrations(BASE);
    let b = bucket::bucket_of(id, BUCKETS);
    let (page, _) = bucket::read_page(store, &root, b, 0).expect("page")?;
    page.entries.into_iter().find(|e| e.id == id)
}

#[test]
fn an_entry_is_final_only_for_a_final_record_not_waiting_to_retry() {
    let mut r = record();
    assert_eq!(entry_of(&r).state, State::Active);
    assert_eq!(entry_of(&r).runner, Some(("n1".into(), "e1".into())));
    r.phase = Phase::Failed;
    assert_eq!(entry_of(&r).state, State::Final);
    r.retry_at_millis = Some(9);
    assert_eq!(entry_of(&r).state, State::Active);
    r.ephemeral = None;
    assert_eq!(entry_of(&r).runner, None);
}

#[test]
fn an_end_moves_the_record_and_marks_its_entry_final() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    assert!(end(&store, (BASE, BUCKETS), r, at, (Phase::Failed, "boom")));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.phase, Phase::Failed);
    assert_eq!(read.reason.as_deref(), Some("boom"));
    assert!(!read.queued);
    assert_eq!(entry(&store, "m1").map(|e| e.state), Some(State::Final));
}

#[test]
fn an_end_keeps_a_cancel_written_meanwhile() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    let mut cancelled = r.clone();
    cancelled.cancel_requested = true;
    cancelled.signals = vec!["go".into()];
    record::swap(&store, BASE, at, &cancelled)
        .expect("swap")
        .expect("moved");
    assert!(end(
        &store,
        (BASE, BUCKETS),
        r,
        at,
        (Phase::Cancelled, "asked")
    ));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.phase, Phase::Cancelled);
    assert!(read.cancel_requested);
    assert_eq!(read.signals, vec!["go".to_owned()]);
}

#[test]
fn an_end_leaves_a_record_another_run_made_its_own() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    let mut taken = r.clone();
    taken.ephemeral = Some("e2".into());
    record::swap(&store, BASE, at, &taken)
        .expect("swap")
        .expect("moved");
    assert!(!end(
        &store,
        (BASE, BUCKETS),
        r,
        at,
        (Phase::Failed, "late")
    ));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.phase, Phase::Copying);
    assert_eq!(read.ephemeral.as_deref(), Some("e2"));
    assert_eq!(entry(&store, "m1").map(|e| e.state), Some(State::Active));
}

#[test]
fn a_record_never_run_fails_naming_why() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    never_ran(&store, (BASE, BUCKETS), r, at, "no threads");
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.phase, Phase::Failed);
    assert_eq!(
        read.reason.as_deref(),
        Some("the migration's thread did not start: no threads")
    );
}

#[test]
fn a_retry_that_could_not_begin_waits_again_with_its_entry_active() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    assert!(wait_again(&store, (BASE, BUCKETS), r, at, ("busy", 99)));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.phase, Phase::Failed);
    assert_eq!(read.retry_at_millis, Some(99));
    assert_eq!(entry(&store, "m1").map(|e| e.state), Some(State::Active));
}

#[test]
fn a_wait_again_keeps_signals_written_meanwhile() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    let mut signalled = r.clone();
    signalled.signals = vec!["go".into()];
    record::swap(&store, BASE, at, &signalled)
        .expect("swap")
        .expect("moved");
    assert!(wait_again(&store, (BASE, BUCKETS), r, at, ("busy", 99)));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.retry_at_millis, Some(99));
    assert_eq!(read.signals, vec!["go".to_owned()]);
}

#[test]
fn a_wait_again_ends_a_run_cancelled_meanwhile() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    let mut cancelled = r.clone();
    cancelled.cancel_requested = true;
    record::swap(&store, BASE, at, &cancelled)
        .expect("swap")
        .expect("moved");
    assert!(!wait_again(&store, (BASE, BUCKETS), r, at, ("busy", 99)));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.phase, Phase::Cancelled);
    assert_eq!(read.retry_at_millis, None);
    assert_eq!(entry(&store, "m1").map(|e| e.state), Some(State::Final));
}

#[test]
fn a_wait_again_leaves_a_record_another_run_took() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    let at = stored(&store, &r);
    let mut taken = r.clone();
    taken.node = Some("n2".into());
    record::swap(&store, BASE, at, &taken)
        .expect("swap")
        .expect("moved");
    assert!(!wait_again(&store, (BASE, BUCKETS), r, at, ("busy", 99)));
    let (read, _) = record::read(&store, BASE, "m1")
        .expect("read")
        .expect("some");
    assert_eq!(read.node.as_deref(), Some("n2"));
    assert_eq!(read.retry_at_millis, None);
}

#[test]
fn a_record_waiting_to_retry_is_not_marked_final() {
    let store = Emulator::new(1 << 20, 3);
    let mut r = record();
    stored(&store, &r);
    r.phase = Phase::Failed;
    r.retry_at_millis = Some(5);
    mark_final(&store, (BASE, BUCKETS), &r);
    assert_eq!(entry(&store, "m1").map(|e| e.state), Some(State::Active));
    r.retry_at_millis = None;
    mark_final(&store, (BASE, BUCKETS), &r);
    assert_eq!(entry(&store, "m1").map(|e| e.state), Some(State::Final));
}

#[test]
fn a_restored_entry_names_the_record_s_runner() {
    let store = Emulator::new(1 << 20, 3);
    let r = record();
    record::create(&store, BASE, &r)
        .expect("create")
        .expect("new");
    let mut loser = r.clone();
    loser.ephemeral = Some("lost".into());
    let root = bucket::migrations(BASE);
    bucket::put(&store, &root, BUCKETS, &entry_of(&loser)).expect("entry");
    restore_entry(&store, (BASE, BUCKETS), "m1");
    assert_eq!(entry(&store, "m1"), Some(entry_of(&r)));
    // A run with no record leaves no entry.
    restore_entry(&store, (BASE, BUCKETS), "m2");
    assert_eq!(entry(&store, "m2"), None);
}
