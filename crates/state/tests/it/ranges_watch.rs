//! A watch through the range store goes to the group whose range holds the
//! prefix, and a token is only ever sent back to the group that gave it,
//! once, whoever else watches the prefix: once the map moves the prefix, or
//! the group says it no longer holds it, the watcher is told to start again
//! from a head (docs/specs/metadata-on-state
//! AC-26).

// ARITH: tokens in a scripted fake, small.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use oss_blob::BlobError;
use oss_blob::state::{StateStore, Watched};
use oss_state::command::{Change, Query, Reply};
use oss_state::ranges::{Groups, ROOT, RangeStore};
use oss_state::wire::Request;

#[derive(Default)]
struct Fake {
    // Root map: start -> group.
    map: Mutex<BTreeMap<String, u64>>,
    // Watches each group was asked: its `after`.
    asked: Mutex<Vec<(u64, Option<u64>)>>,
    wrong_range: Mutex<Option<u64>>,
    // Groups that answer as one whose range no longer holds the prefix.
    gone: Mutex<Vec<u64>>,
    // Every group numbers its tokens from 0, so tokens of two groups meet.
    same_numbers: bool,
    root_reads: Mutex<u64>,
}

impl Groups for &Fake {
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply> {
        if group == ROOT {
            *self.root_reads.lock().unwrap() += 1;
            let map = self.map.lock().unwrap();
            return match request {
                Request::Query(Query::List { .. }) => Some(Reply::Page {
                    keys: map.keys().map(|s| (format!("ranges/{s}"), 8)).collect(),
                    truncated: false,
                }),
                Request::Query(Query::Get { key }) => Some(Reply::Value(
                    map.get(key.strip_prefix("ranges/")?)
                        .map(|id| (1, id.to_le_bytes().to_vec())),
                )),
                _ => None,
            };
        }
        let Request::Query(Query::Watch { after, prefix, .. }) = request else {
            return None;
        };
        self.asked.lock().unwrap().push((group, *after));
        if *self.wrong_range.lock().unwrap() == Some(group) {
            return Some(Reply::WrongRange {
                start: String::new(),
                end: None,
                epoch: 0,
            });
        }
        if self.gone.lock().unwrap().contains(&group) && after.is_some() {
            return Some(Reply::TooOld);
        }
        let base = if self.same_numbers { 0 } else { group * 100 };
        let token = after.unwrap_or(base) + 1;
        Some(Reply::Watched {
            events: vec![Change {
                index: token,
                key: format!("{prefix}stripe-0"),
                generation: Some(token),
            }],
            token,
            more: false,
        })
    }

    fn draw(&self) -> Option<u64> {
        Some(1)
    }

    fn start_child(&self, _: u64, _: u64) -> bool {
        true
    }
}

fn token(w: Option<Watched>) -> u64 {
    match w {
        Some(Watched::Changes { token, .. }) => token,
        other => panic!("changes expected: {other:?}"),
    }
}

fn too_old(w: Option<Watched>) -> bool {
    matches!(w, Some(Watched::TooOld))
}

const HOLD: Duration = Duration::ZERO;

#[test]
fn a_watch_goes_to_the_range_holding_its_prefix_and_keeps_to_that_group() {
    let f = Fake::default();
    f.map
        .lock()
        .unwrap()
        .extend([(String::new(), 2), ("m".to_owned(), 3)]);
    let store = RangeStore::new(&f);
    let head = token(store.watch("x/", None, 8, HOLD).unwrap());
    assert_eq!(head, 301, "the upper range's group answered");
    let next = token(store.watch("x/", Some(head), 8, HOLD).unwrap());
    assert_eq!(next, 302);
    assert_eq!(*f.asked.lock().unwrap(), [(3, None), (3, Some(301))]);
    // Another prefix in the lower range has its own group and tokens.
    assert_eq!(token(store.watch("a/", None, 8, HOLD).unwrap()), 201);
}

#[test]
fn a_token_from_a_group_the_map_no_longer_routes_to_is_too_old() {
    let f = Fake::default();
    f.map.lock().unwrap().insert(String::new(), 2);
    let store = RangeStore::new(&f);
    let head = token(store.watch("x/", None, 8, HOLD).unwrap());
    // The prefix moves to group 5: group 2's token means nothing there.
    f.map.lock().unwrap().insert("w".to_owned(), 5);
    store.reload().unwrap();
    assert!(too_old(store.watch("x/", Some(head), 8, HOLD).unwrap()));
    assert!(
        !f.asked.lock().unwrap().contains(&(5, Some(head))),
        "the token never reaches another group"
    );
    // A head starts the chain on the new group, and its token goes on.
    let again = token(store.watch("x/", None, 8, HOLD).unwrap());
    assert_eq!(again, 501);
    assert_eq!(token(store.watch("x/", Some(again), 8, HOLD).unwrap()), 502);
}

#[test]
fn a_group_that_no_longer_holds_the_prefix_ends_the_chain() {
    let f = Fake::default();
    f.map.lock().unwrap().insert(String::new(), 2);
    let store = RangeStore::new(&f);
    let head = token(store.watch("x/", None, 8, HOLD).unwrap());
    *f.wrong_range.lock().unwrap() = Some(2);
    assert!(too_old(store.watch("x/", Some(head), 8, HOLD).unwrap()));
    assert!(too_old(store.watch("x/", None, 8, HOLD).unwrap()));
}

#[test]
fn the_map_itself_is_not_watched() {
    let f = Fake::default();
    let store = RangeStore::new(&f);
    assert!(matches!(
        store.watch("ranges/", None, 8, HOLD),
        Err(BlobError::InvalidArgument(_))
    ));
}

#[test]
fn a_token_goes_back_only_to_its_group_whoever_else_watches_the_prefix() {
    let f = Fake {
        same_numbers: true,
        ..Fake::default()
    };
    f.map.lock().unwrap().insert(String::new(), 2);
    let store = RangeStore::new(&f);
    // Caller A starts on group 2; the prefix moves to group 5; caller B
    // starts there. Both groups number from 0, so A's token is one group 5
    // also gives.
    let a = token(store.watch("x/", None, 8, HOLD).unwrap());
    f.map.lock().unwrap().insert("w".to_owned(), 5);
    store.reload().unwrap();
    let b = token(store.watch("x/", None, 8, HOLD).unwrap());
    assert_eq!(a, b, "the same number from two groups");
    assert!(too_old(store.watch("x/", Some(a), 8, HOLD).unwrap()));
    assert!(
        !f.asked.lock().unwrap().contains(&(5, Some(a))),
        "a token two groups gave goes to neither: {:?}",
        f.asked.lock().unwrap()
    );
}

#[test]
fn a_token_is_used_once_and_one_never_given_is_too_old() {
    let f = Fake::default();
    f.map.lock().unwrap().insert(String::new(), 2);
    let store = RangeStore::new(&f);
    let head = token(store.watch("x/", None, 8, HOLD).unwrap());
    assert!(too_old(store.watch("x/", Some(head + 7), 8, HOLD).unwrap()));
    let next = token(store.watch("x/", Some(head), 8, HOLD).unwrap());
    assert!(too_old(store.watch("x/", Some(head), 8, HOLD).unwrap()));
    // Another prefix's token is not this prefix's.
    assert!(too_old(store.watch("y/", Some(next), 8, HOLD).unwrap()));
    assert_eq!(
        f.asked.lock().unwrap().len(),
        2,
        "only the head and one continuation were asked"
    );
}

#[test]
fn a_group_that_says_too_old_has_the_map_read_again() {
    let f = Fake::default();
    f.map.lock().unwrap().insert(String::new(), 2);
    let store = RangeStore::new(&f);
    let head = token(store.watch("x/", None, 8, HOLD).unwrap());
    // The prefix moved to 5, but this store's map is old; group 2 knows.
    f.map.lock().unwrap().insert("w".to_owned(), 5);
    f.gone.lock().unwrap().push(2);
    let reads = *f.root_reads.lock().unwrap();
    assert!(too_old(store.watch("x/", Some(head), 8, HOLD).unwrap()));
    assert!(
        *f.root_reads.lock().unwrap() > reads,
        "the map is read again"
    );
    assert_eq!(token(store.watch("x/", None, 8, HOLD).unwrap()), 501);
}
