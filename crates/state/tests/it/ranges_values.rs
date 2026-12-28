//! Listings with values over the range map (docs/specs/metadata-on-state
//! AC-34): a prefix's registers come from every range it overlaps, in
//! order, a page bounded by bytes and by a listing page's keys; a range
//! with a split pending is asked again, never left out of a page.

use std::collections::HashMap;
use std::sync::Mutex;

use oss_blob::BlobError;
use oss_blob::state::StateStore;
use oss_blob::store::MAX_LIST_KEYS;
use oss_state::command::{Op, Reply};
use oss_state::range::RangeOp;
use oss_state::ranges::{Groups, ROOT, RangeStore};
use oss_state::wire::Request;
use oss_state::{Kv, Query};

/// The root and two range groups, `a..m` (group 2) and `m..` (group 3),
/// each a register map answering as a leader would.
struct Two(Mutex<HashMap<u64, Kv>>);

fn apply(kv: &mut Kv, index: u64, op: Op) {
    assert!(matches!(
        kv.apply_at(&op, index),
        Reply::Done | Reply::Swap(_)
    ));
}

fn create(key: &str, value: &[u8]) -> Op {
    Op::Create {
        key: key.to_owned(),
        value: value.to_vec(),
        rand: 7,
    }
}

fn range(start: &str, end: Option<&str>) -> Op {
    Op::Range(RangeOp::Init {
        start: start.to_owned(),
        end: end.map(str::to_owned),
    })
}

impl Two {
    fn new(keys: &[&str]) -> Self {
        let mut root = Kv::new(1 << 20);
        apply(&mut root, 1, create("ranges/", &2u64.to_le_bytes()));
        apply(&mut root, 2, create("ranges/m", &3u64.to_le_bytes()));
        let (mut low, mut high) = (Kv::new(64 << 20), Kv::new(64 << 20));
        apply(&mut low, 1, range("", Some("m")));
        apply(&mut high, 1, range("m", None));
        for k in keys {
            let kv = if *k < "m" { &mut low } else { &mut high };
            apply(kv, 2, create(k, k.as_bytes()));
        }
        Self(Mutex::new(HashMap::from([
            (ROOT, root),
            (2, low),
            (3, high),
        ])))
    }
}

impl Groups for Two {
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply> {
        let mut groups = self.0.lock().unwrap();
        let kv = groups.get_mut(&group)?;
        match request {
            Request::Query(q) => Some(kv.query(q)),
            Request::Op(op) => Some(kv.apply_at(op, 9)),
        }
    }

    fn draw(&self) -> Option<u64> {
        Some(7)
    }

    fn start_child(&self, _: u64, _: u64) -> bool {
        false
    }
}

/// Every register under `prefix`, page by page of `max_bytes`: the keys
/// and the number of pages.
fn walk(store: &RangeStore<Two>, prefix: &str, max_bytes: usize) -> (Vec<String>, usize) {
    let (mut keys, mut pages) = (Vec::new(), 0_usize);
    let mut after: Option<String> = None;
    loop {
        // LIST: an in-memory map per group; no store request.
        let page = store
            .list_values(prefix, after.as_deref(), max_bytes, &mut |k, _, v| {
                assert_eq!(k.as_bytes(), v);
                keys.push(k.to_owned());
            })
            .unwrap()
            .expect("the range store serves it");
        pages = pages.saturating_add(1);
        after = keys.last().cloned();
        if !page.truncated {
            return (keys, pages);
        }
    }
}

#[test]
fn a_prefix_over_two_ranges_is_listed_in_order_in_pages_of_bytes() {
    let keys = ["b", "c", "l", "m", "n", "x"];
    let store = RangeStore::new(Two::new(&keys));
    // Each register is 2 bytes of key and value: 3 a page of 5 bytes.
    assert_eq!(walk(&store, "", 5), (keys.map(str::to_owned).to_vec(), 2));
    // One page of all, across both ranges.
    assert_eq!(walk(&store, "", 1 << 20).1, 1);
    assert_eq!(walk(&store, "n", 1 << 20).0, ["n"]);
    assert_eq!(walk(&store, "z", 1 << 20), (Vec::new(), 1));
}

#[test]
fn a_page_over_two_ranges_holds_at_most_a_listing_page_of_keys() {
    let names: Vec<String> = (0..700)
        .flat_map(|i| [format!("a{i:03}"), format!("n{i:03}")])
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let store = RangeStore::new(Two::new(&refs));
    let mut first = 0;
    // LIST: as above.
    let page = store
        .list_values("", None, 1 << 20, &mut |_, _, _| first += 1)
        .unwrap()
        .unwrap();
    assert_eq!(
        (first, page.keys, page.truncated),
        (MAX_LIST_KEYS, MAX_LIST_KEYS, true)
    );
    assert_eq!(
        walk(&store, "", 1 << 20),
        (
            {
                let mut all = names.clone();
                all.sort();
                all
            },
            2
        )
    );
}

#[test]
fn a_range_with_a_split_pending_is_never_left_out_of_a_page() {
    let store = RangeStore::new(Two::new(&["b", "h", "n"]));
    // Group 2 freezes h.. for a split: it would leave "h" out.
    {
        let mut groups = store.groups().0.lock().unwrap();
        let low = groups.get_mut(&2).unwrap();
        let split = Op::Range(RangeOp::Split {
            at: "g".into(),
            child: 9,
            replicas: vec![0, 1, 2],
        });
        assert_eq!(low.apply_at(&split, 3), Reply::Done);
        assert!(matches!(
            low.query(&Query::ListValues {
                prefix: String::new(),
                start_after: None,
                max_bytes: 1 << 20,
            }),
            Reply::Values { entries, .. } if entries.len() == 1
        ));
    }
    // LIST: as above.
    let listed = store.list_values("", None, 1 << 20, &mut |_, _, _| {});
    assert!(matches!(listed, Err(BlobError::Unavailable)), "{listed:?}");
}
