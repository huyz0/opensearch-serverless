use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, PriceClass, S3Op};

use super::{
    DEFAULT_BUCKETS, Entry, Kind, MAX_PAGE_BYTES, MAX_PAGES, Page, State, bucket_of, count, fits,
    mark_final, mark_paused, migrations, page_key, put, read_page, remove, replications, scan,
    scan_unended, write_page,
};

const BASE: &str = "base/";

fn entry(id: &str) -> Entry {
    Entry {
        id: id.to_owned(),
        kind: Kind::Migration,
        source: "src".to_owned(),
        target: "dst \"quoted\"".to_owned(),
        state: State::Active,
        started_millis: 7,
        runner: None,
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

/// Every id in bucket `bucket` of one count, page by page.
fn ids(store: &Emulator, bucket: u32) -> Vec<String> {
    let mut seen = Vec::new();
    let mut number: u32 = 0;
    while let Some((page, _)) = read_page(store, BASE, bucket, number).expect("reads") {
        assert!(page.to_json().len() <= MAX_PAGE_BYTES);
        seen.extend(page.entries.iter().map(|e| e.id.clone()));
        if !page.more {
            break;
        }
        number = number.saturating_add(1);
    }
    seen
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
        .create_register("a/count", br#"{"count":16}"#)
        .expect("writes");
    assert_eq!(count(&store, "a/"), Ok(16));
    store
        .create_register("b/count", br#"{"count":0}"#)
        .expect("writes");
    assert!(count(&store, "b/").is_err());
    store.create_register("c/count", b"{}").expect("writes");
    assert!(count(&store, "c/").is_err());
}

#[test]
fn a_run_lands_in_one_bucket_on_every_node() {
    // Pinned on ids FNV-1a gives these for: a change of hash would hide
    // every registered run.
    assert_eq!(bucket_of("", 1024), 805);
    assert_eq!(bucket_of("m", 1024), 856);
    assert_eq!(bucket_of("run-1", 1024), 860);
    assert_eq!(bucket_of("a-much-longer-migration-id", 1024), 189);
    assert_eq!(bucket_of("a-much-longer-migration-id", 7), 5);
    let used: std::collections::BTreeSet<u32> = (0..1000)
        .map(|n| bucket_of(&format!("run-{n}"), 16))
        .collect();
    assert_eq!(used.len(), 16, "spread over every bucket");
    assert!(used.iter().all(|b| *b < 16));
    assert_eq!(bucket_of("m", 0), 0);
}

#[test]
fn an_entry_is_put_once_made_a_resumes_marked_and_removed() {
    let store = Emulator::new(1 << 20, 3);
    let before = counts(&store);
    put(&store, BASE, 4, &entry("m")).expect("puts");
    assert_eq!(spent(&store, before), (1, 1, 0), "one read and one write");
    let bucket = bucket_of("m", 4);
    let (page, _) = read_page(&store, BASE, bucket, 0)
        .expect("reads")
        .expect("a page");
    assert_eq!(page.entries, [entry("m")]);
    assert!(!page.more);

    let before = counts(&store);
    put(&store, BASE, 4, &entry("m")).expect("puts");
    assert_eq!(spent(&store, before), (1, 0, 0), "already there");

    // The run ends: a mark from another run of it is not applied.
    mark_final(&store, BASE, 4, "m", 6).expect("marks");
    let state = |s: &Emulator| {
        read_page(s, BASE, bucket, 0)
            .expect("reads")
            .expect("a page")
            .0
            .entries[0]
            .state
    };
    assert_eq!(state(&store), State::Active, "not this run's mark");
    mark_final(&store, BASE, 4, "m", 7).expect("marks");
    assert_eq!(state(&store), State::Final);
    let before = counts(&store);
    mark_final(&store, BASE, 4, "m", 7).expect("marks");
    assert_eq!(spent(&store, before), (1, 0, 0), "no change, no write");

    // A resume makes it the new run's, in one read and one write, and the
    // old run's late mark does not end it.
    let resumed = Entry {
        started_millis: 9,
        ..entry("m")
    };
    let before = counts(&store);
    put(&store, BASE, 4, &resumed).expect("puts");
    assert_eq!(spent(&store, before), (1, 1, 0));
    mark_final(&store, BASE, 4, "m", 7).expect("marks");
    assert_eq!(state(&store), State::Active);
    assert_eq!(ids(&store, bucket), ["m"], "one entry");

    remove(&store, BASE, 4, "m", 7).expect("an earlier run's removal");
    assert_eq!(
        ids(&store, bucket),
        ["m"],
        "not the earlier run's to remove"
    );
    remove(&store, BASE, 4, "m", 9).expect("removes");
    assert!(ids(&store, bucket).is_empty());
    remove(&store, BASE, 4, "gone", 1).expect("nothing to remove");
    mark_final(&store, BASE, 4, "never", 1).expect("nothing to mark");
}

#[test]
fn a_full_page_chains_to_the_next_and_freed_room_is_used_again() {
    let store = Emulator::new(1 << 24, 3);
    // One bucket, ids long enough that a page holds a few hundred.
    let long = "x".repeat(200);
    let all: Vec<String> = (0..400).map(|n| format!("{long}-{n}")).collect();
    for id in &all {
        put(&store, BASE, 1, &entry(id)).expect("puts");
    }
    let seen = ids(&store, 0);
    assert_eq!(seen, all, "every entry once, in order");
    let (first, _) = read_page(&store, BASE, 0, 0)
        .expect("reads")
        .expect("a page");
    assert!(first.more, "the bucket chained");
    // An entry on a later page is found to mark and to keep from a repeat.
    let last = all.last().expect("one");
    put(&store, BASE, 1, &entry(last)).expect("puts");
    mark_final(&store, BASE, 1, last, 7).expect("marks");
    assert_eq!(ids(&store, 0).len(), 400);
    // Room freed on the first page is used again before the chain grows.
    remove(&store, BASE, 1, &all[0], 7).expect("removes");
    put(&store, BASE, 1, &entry("again")).expect("puts");
    let (first, _) = read_page(&store, BASE, 0, 0)
        .expect("reads")
        .expect("a page");
    assert!(first.entries.iter().any(|e| e.id == "again"));
}

#[test]
fn a_page_filled_to_its_bound_is_still_read() {
    let store = Emulator::new(1 << 24, 3);
    // Ids of every length near the bound, so one lands on it exactly.
    let mut n: usize = 0;
    loop {
        let (page, _) = read_page(&store, BASE, 0, 0)
            .expect("reads")
            .unwrap_or_default();
        if page.more {
            break;
        }
        let id = format!("{}-{n}", "y".repeat(n % 97));
        put(&store, BASE, 1, &entry(&id)).expect("puts");
        n = n.saturating_add(1);
    }
    let (page, _) = read_page(&store, BASE, 0, 0)
        .expect("reads")
        .expect("a page");
    let mut last = page.clone();
    last.more = false;
    assert!(
        last.to_json().len() <= MAX_PAGE_BYTES,
        "its longer form fits"
    );
    assert!(!fits(&last, &entry("z")) || last.to_json().len() < MAX_PAGE_BYTES);
}

#[test]
fn a_chain_that_names_a_page_never_made_takes_the_next_entry_there() {
    let store = Emulator::new(1 << 20, 3);
    let named = Page {
        entries: vec![entry("first")],
        more: true,
        ..Page::default()
    };
    assert_eq!(write_page(&store, BASE, (0, 0), None, &named), Ok(true));
    // A full first page: nothing more fits.
    let full = Entry {
        id: "z".repeat(MAX_PAGE_BYTES),
        ..entry("big")
    };
    assert!(put(&store, BASE, 1, &full).is_err(), "no page holds it");
    put(&store, BASE, 1, &entry("second")).expect("puts");
    assert_eq!(ids(&store, 0), ["first", "second"]);
}

#[test]
fn a_bucket_of_full_pages_refuses_a_start_at_its_bound() {
    let store = Emulator::new(1 << 26, 3);
    let filler = Entry {
        id: "f".repeat(MAX_PAGE_BYTES - 200),
        ..entry("f")
    };
    for number in 0..MAX_PAGES {
        let page = Page {
            entries: vec![Entry {
                id: format!("{}{number}", filler.id),
                ..filler.clone()
            }],
            more: number + 1 < MAX_PAGES,
            ..Page::default()
        };
        assert_eq!(write_page(&store, BASE, (0, number), None, &page), Ok(true));
    }
    let refused = put(&store, BASE, 1, &entry("one-more")).expect_err("full");
    assert!(refused.contains("full pages"), "{refused}");
}

#[test]
fn starts_racing_on_one_bucket_each_land_once() {
    let store = Arc::new(Emulator::new(1 << 24, 3));
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                for n in 0..40 {
                    put(&*store, BASE, 1, &entry(&format!("{t}-{n}"))).expect("puts");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("joins");
    }
    let mut seen = ids(&store, 0);
    seen.sort();
    let mut want: Vec<String> = (0..4)
        .flat_map(|t| (0..40).map(move |n| format!("{t}-{n}")))
        .collect();
    want.sort();
    assert_eq!(seen, want);
}

#[test]
fn an_item_a_later_build_wrote_survives_this_builds_writes() {
    let store = Emulator::new(1 << 20, 3);
    let later = br#"{"entries":[{"id":"r","kind":"stream","source":"s","target":"t","state":"active","started_millis":1}],"more":false}"#;
    store
        .create_register(&super::page_key(BASE, 0, 0), later)
        .expect("writes");
    put(&store, BASE, 1, &entry("m")).expect("puts");
    mark_final(&store, BASE, 1, "m", 7).expect("marks");
    remove(&store, BASE, 1, "m", 7).expect("removes");
    put(&store, BASE, 1, &entry("r")).expect("puts");
    let (page, _) = read_page(&store, BASE, 0, 0)
        .expect("reads")
        .expect("a page");
    assert!(page.entries.is_empty(), "this build reads none of it");
    assert_eq!(page.unread.len(), 1, "kept, and never named twice");
    assert!(page.to_json().contains(r#""kind":"stream""#));
}

#[test]
fn a_page_that_is_not_one_is_refused() {
    assert!(Page::parse(b"not json").is_err());
    assert!(Page::parse(b"{}").is_err());
    let page = Page::parse(
        br#"{"entries":[{"id":"a","kind":"migration","source":"s","target":"t","state":"active","started_millis":3},{"id":"b","kind":"other"}],"more":true}"#,
    )
    .expect("parses");
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.unread.len(), 1);
    assert!(page.more);
    let again = Page::parse(page.to_json().as_bytes()).expect("parses");
    assert_eq!(again, page, "reads back as written");
}

#[test]
fn a_page_past_its_bound_is_never_written() {
    let store = Emulator::new(1 << 20, 3);
    let page = Page {
        entries: vec![Entry {
            id: "w".repeat(MAX_PAGE_BYTES),
            ..entry("w")
        }],
        ..Page::default()
    };
    assert!(write_page(&store, BASE, (0, 0), None, &page).is_err());
    assert_eq!(read_page(&store, BASE, 0, 0), Ok(None));
}

#[test]
fn each_registry_keeps_its_own_keys_and_the_migration_keys_are_unchanged() {
    assert_eq!(page_key(&migrations("d/"), 7, 2), "d/migration-buckets/7/2");
    assert_eq!(
        page_key(&replications("d/"), 7, 2),
        "d/replication-buckets/7/2"
    );
    let store = Emulator::new(1 << 20, 3);
    count(&store, &migrations("d/")).expect("a count");
    let mut buf = vec![0u8; 256];
    assert!(
        store
            .read_register("d/migration-buckets/count", &mut buf)
            .expect("reads")
            .is_some(),
        "the count a cluster already holds"
    );
    let mut follow = entry("f");
    follow.kind = Kind::Replication;
    put(&store, &replications("d/"), 4, &follow).expect("puts");
    assert!(
        scan(&store, &migrations("d/"), bucket_of("f", 4))
            .expect("scans")
            .is_empty()
    );
    let found = scan(&store, &replications("d/"), bucket_of("f", 4)).expect("scans");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, Kind::Replication);
}

#[test]
fn a_paused_entry_is_kept_out_of_a_scan_of_active_runs_and_marked_back() {
    let store = Emulator::new(1 << 20, 3);
    let root = replications("d/");
    let mut follow = entry("f");
    follow.kind = Kind::Replication;
    put(&store, &root, 4, &follow).expect("puts");
    let b = bucket_of("f", 4);
    // Another start's mark is not applied.
    mark_paused(&store, &root, 4, ("f", follow.started_millis + 1), true).expect("marks");
    assert_eq!(scan(&store, &root, b).expect("scans").len(), 1);
    mark_paused(&store, &root, 4, ("f", follow.started_millis), true).expect("marks");
    assert!(scan(&store, &root, b).expect("scans").is_empty());
    let unended = scan_unended(&store, &root, b).expect("scans");
    assert_eq!(unended.len(), 1);
    assert_eq!(unended[0].state, State::Paused);
    // A paused entry is not marked paused twice, and is marked active again.
    mark_paused(&store, &root, 4, ("f", follow.started_millis), false).expect("marks");
    assert_eq!(scan(&store, &root, b).expect("scans").len(), 1);
    // A final entry is neither paused nor resumed, and no scan names it.
    mark_final(&store, &root, 4, "f", follow.started_millis).expect("marks");
    mark_paused(&store, &root, 4, ("f", follow.started_millis), true).expect("marks");
    mark_paused(&store, &root, 4, ("f", follow.started_millis), false).expect("marks");
    assert!(scan_unended(&store, &root, b).expect("scans").is_empty());
}
