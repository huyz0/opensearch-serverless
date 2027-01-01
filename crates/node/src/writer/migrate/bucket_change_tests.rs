use oss_blob::{BlobStore, Emulator, PriceClass, S3Op};

use super::super::bucket::{
    Entry, Kind, State, bucket_of, mark_final, page_key, put, read_page, remove,
};
use super::scan_pruning;

const BASE: &str = "base/";
const COUNT: u32 = 1;

fn follow(id: &str, state: State) -> Entry {
    Entry {
        id: id.to_owned(),
        kind: Kind::Replication,
        source: "remote:leader".to_owned(),
        target: id.to_owned(),
        state,
        started_millis: 7,
        runner: None,
    }
}

fn writes(store: &Emulator) -> u64 {
    store.meter().count(S3Op::Put)
}

fn gets(store: &Emulator) -> u64 {
    store.meter().class_total(PriceClass::GetClass)
}

/// Page 0 of the one bucket, as an older build left it: an ended follow,
/// an ended migration, a live follow and an item of a later build.
fn older(store: &Emulator) {
    let page = br#"{"entries":[
        {"id":"ended","kind":"replication","source":"r:l","target":"ended","state":"final","started_millis":7},
        {"id":"migrated","kind":"migration","source":"s","target":"t","state":"final","started_millis":7},
        {"id":"live","kind":"replication","source":"r:l","target":"live","state":"active","started_millis":7},
        {"id":"later","kind":"stream","source":"s","target":"t","state":"active","started_millis":1}
    ],"more":false}"#;
    store
        .create_register(&page_key(BASE, 0, 0), page)
        .expect("writes");
}

fn ids(store: &Emulator) -> (Vec<String>, usize) {
    let (page, _) = read_page(store, BASE, 0, 0).expect("reads").expect("page");
    (
        page.entries.iter().map(|e| e.id.clone()).collect(),
        page.unread.len(),
    )
}

#[test]
fn the_server_prunes_ended_follows_once_and_keeps_the_rest() {
    let store = Emulator::new(1 << 20, 3);
    older(&store);
    let before = writes(&store);
    let unended = scan_pruning(&store, BASE, 0).expect("scans");
    assert_eq!(
        unended.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["live"]
    );
    assert_eq!(
        writes(&store).saturating_sub(before),
        1,
        "one write a page with ended follows"
    );
    // A migration's final entry and a later build's item are kept.
    assert_eq!(
        ids(&store),
        (vec!["migrated".to_owned(), "live".to_owned()], 1)
    );
    let (writes_before, gets_before) = (writes(&store), gets(&store));
    scan_pruning(&store, BASE, 0).expect("scans");
    assert_eq!(
        writes(&store),
        writes_before,
        "nothing left to prune: no write"
    );
    assert_eq!(
        gets(&store).saturating_sub(gets_before),
        1,
        "one GET a page"
    );
}

#[test]
fn a_write_the_registry_makes_anyway_leaves_ended_follows_out() {
    let store = Emulator::new(1 << 20, 3);
    older(&store);
    assert_eq!(bucket_of("next", COUNT), 0);
    put(&store, BASE, COUNT, &follow("next", State::Active)).expect("puts");
    assert_eq!(
        ids(&store),
        (
            vec!["migrated".to_owned(), "live".to_owned(), "next".to_owned()],
            1
        )
    );
    // An edit of one entry leaves them out too.
    let store = Emulator::new(1 << 20, 3);
    older(&store);
    mark_final(&store, BASE, COUNT, "live", 7).expect("marks");
    assert_eq!(ids(&store).0, ["migrated", "live"]);
}

#[test]
fn an_ended_follows_entry_is_removed_only_for_the_start_it_names() {
    let store = Emulator::new(1 << 20, 3);
    put(&store, BASE, COUNT, &follow("f", State::Active)).expect("puts");
    // Started again before the first start's stop removed its entry.
    let again = Entry {
        started_millis: 8,
        ..follow("f", State::Active)
    };
    put(&store, BASE, COUNT, &again).expect("puts");
    remove(&store, BASE, COUNT, "f", 7).expect("removes");
    assert_eq!(ids(&store).0, ["f"], "the later start's entry stays");
    remove(&store, BASE, COUNT, "f", 8).expect("removes");
    assert!(ids(&store).0.is_empty());
}

#[test]
fn a_follow_started_again_takes_its_ended_entrys_place() {
    let store = Emulator::new(1 << 20, 3);
    older(&store);
    // Page 0 ends the chain at a page never made, so room is elsewhere too;
    // the id's ended entry is still the one replaced.
    put(&store, BASE, COUNT, &follow("ended", State::Active)).expect("puts");
    let (page, _) = read_page(&store, BASE, 0, 0).expect("reads").expect("page");
    let named: Vec<(&str, State)> = page
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.state))
        .collect();
    assert_eq!(
        named,
        [
            ("ended", State::Active),
            ("migrated", State::Final),
            ("live", State::Active)
        ]
    );
    assert!(
        read_page(&store, BASE, 0, 1).expect("reads").is_none(),
        "no second page"
    );
}
