use oss_blob::{BlobStore, Emulator, PriceClass, S3Op};

use super::{
    DEFAULT_BUCKETS, Entry, Kind, MAX_PAGE_BYTES, Page, State, add, bucket_of, count, read_page,
    set,
};

const BASE: &str = "base/";

fn entry(id: &str) -> Entry {
    Entry {
        id: id.to_owned(),
        kind: Kind::Migration,
        source: "src".to_owned(),
        target: "dst \"quoted\"".to_owned(),
        state: State::Active,
    }
}

fn spent(store: &Emulator, before: (u64, u64, u64)) -> (u64, u64, u64) {
    let now = counts(store);
    (
        now.0.saturating_sub(before.0),
        now.1.saturating_sub(before.1),
        now.2.saturating_sub(before.2),
    )
}

fn counts(store: &Emulator) -> (u64, u64, u64) {
    let meter = store.meter();
    (
        meter.class_total(PriceClass::GetClass),
        meter
            .count(S3Op::Put)
            .saturating_add(meter.count(S3Op::Copy)),
        meter.count(S3Op::List),
    )
}

#[test]
fn the_count_is_chosen_once_and_read_after() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(count(&store, BASE), Ok(DEFAULT_BUCKETS));
    let before = counts(&store);
    assert_eq!(count(&store, BASE), Ok(DEFAULT_BUCKETS));
    assert_eq!(spent(&store, before), (1, 0, 0), "one read once chosen");
}

#[test]
fn a_recorded_count_is_kept_and_a_bad_one_refused() {
    let store = Emulator::new(1 << 20, 3);
    store
        .create_register("a/migration-buckets/count", br#"{"count":16}"#)
        .expect("writes");
    assert_eq!(count(&store, "a/"), Ok(16));
    store
        .create_register("b/migration-buckets/count", br#"{"count":0}"#)
        .expect("writes");
    assert!(count(&store, "b/").is_err());
    store
        .create_register("c/migration-buckets/count", b"{}")
        .expect("writes");
    assert!(count(&store, "c/").is_err());
}

#[test]
fn a_run_lands_in_one_bucket_on_every_node() {
    // Pinned: a change of hash would hide every registered run.
    assert_eq!(bucket_of("", 1024), 805);
    assert_eq!(bucket_of("m", 1024), bucket_of("m", 1024));
    assert!((0..1000).all(|n| bucket_of(&format!("run-{n}"), 16) < 16));
    let used: std::collections::BTreeSet<u32> = (0..1000)
        .map(|n| bucket_of(&format!("run-{n}"), 16))
        .collect();
    assert_eq!(used.len(), 16, "spread over every bucket");
    assert_eq!(bucket_of("m", 0), 0);
}

#[test]
fn an_entry_is_added_once_marked_and_dropped() {
    let store = Emulator::new(1 << 20, 3);
    let before = counts(&store);
    add(&store, BASE, 4, &entry("m")).expect("adds");
    assert_eq!(spent(&store, before), (1, 1, 0), "one read and one write");
    let bucket = bucket_of("m", 4);
    let (page, _) = read_page(&store, BASE, bucket, 0)
        .expect("reads")
        .expect("a page");
    assert_eq!(page.entries, [entry("m")]);
    assert!(!page.more);

    let before = counts(&store);
    add(&store, BASE, 4, &entry("m")).expect("adds");
    assert_eq!(spent(&store, before), (1, 0, 0), "already there");

    set(&store, BASE, 4, "m", Some(State::Final)).expect("marks");
    let (page, _) = read_page(&store, BASE, bucket, 0)
        .expect("reads")
        .expect("a page");
    assert_eq!(page.entries[0].state, State::Final);
    let before = counts(&store);
    set(&store, BASE, 4, "m", Some(State::Final)).expect("marks");
    assert_eq!(spent(&store, before), (1, 0, 0), "no change, no write");

    set(&store, BASE, 4, "m", None).expect("drops");
    let (page, _) = read_page(&store, BASE, bucket, 0)
        .expect("reads")
        .expect("a page");
    assert!(page.entries.is_empty());
    set(&store, BASE, 4, "gone", None).expect("nothing to drop");
    set(&store, BASE, 4, "never", Some(State::Final)).expect("nothing to mark");
}

#[test]
fn a_full_page_chains_to_the_next_and_nothing_is_lost() {
    let store = Emulator::new(1 << 24, 3);
    // One bucket, ids long enough that a page holds a few hundred.
    let long = "x".repeat(200);
    let ids: Vec<String> = (0..400).map(|n| format!("{long}-{n}")).collect();
    for id in &ids {
        add(&store, BASE, 1, &entry(id)).expect("adds");
    }
    let mut seen = Vec::new();
    let mut number = 0;
    loop {
        let (page, _) = read_page(&store, BASE, 0, number)
            .expect("reads")
            .expect("a page");
        assert!(page.to_json().len() <= MAX_PAGE_BYTES);
        seen.extend(page.entries.iter().map(|e| e.id.clone()));
        if !page.more {
            break;
        }
        number += 1;
    }
    assert!(number >= 2, "the bucket chained: {number}");
    assert_eq!(seen, ids, "every entry once, in order");
    // An entry on a later page is found to mark and to keep from a repeat.
    let last = ids.last().expect("one");
    add(&store, BASE, 1, &entry(last)).expect("adds");
    set(&store, BASE, 1, last, Some(State::Final)).expect("marks");
    let (page, _) = read_page(&store, BASE, 0, number)
        .expect("reads")
        .expect("a page");
    assert_eq!(page.entries.last().map(|e| e.state), Some(State::Final));
}

#[test]
fn a_page_that_is_not_one_is_refused() {
    assert!(Page::parse(b"not json").is_err());
    assert!(Page::parse(b"{}").is_err());
    let kept = Page::parse(
        br#"{"entries":[{"id":"a","kind":"migration","source":"s","target":"t","state":"active"},{"id":"b","kind":"other"}],"more":true}"#,
    )
    .expect("parses");
    assert_eq!(kept.entries.len(), 1, "an entry it cannot read is left out");
    assert!(kept.more);
}
