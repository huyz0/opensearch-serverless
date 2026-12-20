//! The range store's split driver against a scripted root and range group:
//! each step of begin, finish and abort, including the paths a stopped or
//! raced driver takes (docs/specs/ebs-state-role AC-30).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::BlobError;
use oss_blob::register::SwapOutcome;
use oss_state::command::{Op, Query, Reply};
use oss_state::range::{Pending, RangeOp, RangeState};
use oss_state::ranges::{Groups, ROOT, RangeStore, SplitOutcome};
use oss_state::wire::Request;

const PARENT: u64 = 2;
const CHILD: u64 = 3;

#[derive(Default)]
struct Fake {
    root: Mutex<BTreeMap<String, (u64, u64)>>,
    pending: Mutex<Option<Pending>>,
    log: Mutex<Vec<&'static str>>,
    child_up: AtomicBool,
    refuse_split: AtomicBool,
    // A key another driver creates just before this one's create lands.
    race: Mutex<Option<(String, u64)>>,
}

impl Fake {
    fn with_pending(at: &str) -> Self {
        let f = Self::default();
        *f.pending.lock().unwrap() = Some(pending(at));
        f
    }

    fn saw(&self, what: &str) -> bool {
        self.log.lock().unwrap().contains(&what)
    }
}

fn pending(at: &str) -> Pending {
    Pending {
        at: at.to_owned(),
        child: CHILD,
        replicas: vec![0, 1, 2],
        digest: 0,
        len: 0,
    }
}

impl Groups for &Fake {
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply> {
        if group == ROOT {
            let mut root = self.root.lock().unwrap();
            return match request {
                Request::Query(Query::List { .. }) => Some(Reply::Page {
                    keys: root.keys().map(|k| (k.clone(), 9)).collect(),
                    truncated: false,
                }),
                Request::Query(Query::Get { key }) => Some(Reply::Value(
                    root.get(key).map(|(g, id)| (*g, id.to_le_bytes().to_vec())),
                )),
                Request::Op(Op::Create { key, value, .. }) => {
                    if let Some((k, id)) = self.race.lock().unwrap().take() {
                        root.insert(k, (1, id));
                        return Some(Reply::Swap(SwapOutcome::Conflict(None)));
                    }
                    if root.contains_key(key) {
                        return Some(Reply::Swap(SwapOutcome::Conflict(None)));
                    }
                    let id = u64::from_le_bytes(value[..].try_into().unwrap());
                    root.insert(key.clone(), (1, id));
                    Some(Reply::Swap(SwapOutcome::Applied(1)))
                }
                Request::Op(Op::Delete { key, .. }) => {
                    self.log.lock().unwrap().push("deleted");
                    Some(Reply::Deleted(root.remove(key).is_some()))
                }
                _ => None,
            };
        }
        let mut pending = self.pending.lock().unwrap();
        match request {
            Request::Query(Query::Range) => Some(Reply::Range(Box::new(RangeState {
                bounded: true,
                pending: pending.clone(),
                ..RangeState::default()
            }))),
            Request::Op(Op::Range(RangeOp::Split { at, .. })) => {
                if self.refuse_split.load(Ordering::SeqCst) {
                    return Some(Reply::Refused("no"));
                }
                *pending = Some(pending_for(at));
                Some(Reply::Done)
            }
            Request::Op(Op::Range(RangeOp::Shrink { .. })) => {
                *pending = None;
                self.log.lock().unwrap().push("shrink");
                Some(Reply::Done)
            }
            Request::Op(Op::Range(RangeOp::CancelSplit { .. })) => {
                *pending = None;
                self.log.lock().unwrap().push("cancel");
                Some(Reply::Done)
            }
            _ => None,
        }
    }

    fn draw(&self) -> Option<u64> {
        Some(1)
    }

    fn start_child(&self, _: u64, _: u64) -> bool {
        self.child_up.load(Ordering::SeqCst)
    }
}

fn pending_for(at: &str) -> Pending {
    pending(at)
}

fn put_root(f: &Fake, key: &str, id: u64) {
    f.root.lock().unwrap().insert(key.to_owned(), (1, id));
}

#[test]
fn begin_takes_a_new_split_a_repeat_of_it_and_refuses_another() {
    let f = Fake::default();
    let s = RangeStore::new(&f);
    s.begin_split(PARENT, "m", CHILD, vec![0, 1, 2]).unwrap();
    // The same split asked again is the one already pending.
    f.refuse_split.store(true, Ordering::SeqCst);
    s.begin_split(PARENT, "m", CHILD, vec![0, 1, 2]).unwrap();
    // Another key or child is refused, with the reason a caller can act on.
    assert!(matches!(
        s.begin_split(PARENT, "q", CHILD, vec![0, 1, 2]),
        Err(BlobError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.begin_split(PARENT, &"k".repeat(2_000), CHILD, vec![0]),
        Err(BlobError::InvalidArgument(_))
    ));
}

#[test]
fn finish_with_no_split_pending_is_idle_and_abort_too() {
    let f = Fake::default();
    let s = RangeStore::new(&f);
    assert_eq!(s.finish_split(PARENT).unwrap(), SplitOutcome::Idle);
    assert_eq!(s.abort_split(PARENT).unwrap(), SplitOutcome::Idle);
}

#[test]
fn a_child_that_is_not_serving_leaves_the_split_waiting() {
    let f = Fake::with_pending("m");
    let s = RangeStore::new(&f);
    assert_eq!(s.finish_split(PARENT).unwrap(), SplitOutcome::Waiting);
    assert!(f.root.lock().unwrap().is_empty(), "nothing committed");
}

#[test]
fn a_serving_child_commits_the_split_through_the_root() {
    let f = Fake::with_pending("m");
    f.child_up.store(true, Ordering::SeqCst);
    let s = RangeStore::new(&f);
    assert_eq!(s.finish_split(PARENT).unwrap(), SplitOutcome::Committed);
    assert_eq!(f.root.lock().unwrap().get("ranges/m"), Some(&(1, CHILD)));
    assert!(f.saw("shrink"));
}

#[test]
fn a_driver_that_stopped_after_the_root_create_is_finished_by_the_next() {
    let f = Fake::with_pending("m");
    put_root(&f, "ranges/m", CHILD);
    let s = RangeStore::new(&f);
    assert_eq!(s.finish_split(PARENT).unwrap(), SplitOutcome::Committed);
    assert!(f.saw("shrink"));
}

#[test]
fn a_tombstone_in_the_split_key_cancels_it() {
    let f = Fake::with_pending("m");
    put_root(&f, "ranges/m", 0);
    let s = RangeStore::new(&f);
    assert_eq!(s.finish_split(PARENT).unwrap(), SplitOutcome::Cancelled);
    assert!(f.saw("cancel"));
}

#[test]
fn another_range_holding_the_split_key_is_refused() {
    let f = Fake::with_pending("m");
    put_root(&f, "ranges/m", 77);
    let s = RangeStore::new(&f);
    assert!(matches!(
        s.finish_split(PARENT),
        Err(BlobError::InvalidArgument(_))
    ));
    assert!(!f.saw("shrink") && !f.saw("cancel"));
}

#[test]
fn a_create_another_driver_won_is_read_and_followed() {
    let f = Fake::with_pending("m");
    f.child_up.store(true, Ordering::SeqCst);
    *f.race.lock().unwrap() = Some(("ranges/m".into(), CHILD));
    let s = RangeStore::new(&f);
    assert_eq!(s.finish_split(PARENT).unwrap(), SplitOutcome::Committed);
    assert!(f.saw("shrink"));
}

#[test]
fn an_abort_leaves_a_tombstone_only_until_the_freeze_is_lifted() {
    let f = Fake::with_pending("m");
    let s = RangeStore::new(&f);
    assert_eq!(s.abort_split(PARENT).unwrap(), SplitOutcome::Cancelled);
    assert!(f.saw("cancel") && f.saw("deleted"));
    assert!(f.root.lock().unwrap().is_empty(), "the key can split again");
}

#[test]
fn an_abort_that_lost_to_the_create_finishes_the_split_instead() {
    let f = Fake::with_pending("m");
    *f.race.lock().unwrap() = Some(("ranges/m".into(), CHILD));
    let s = RangeStore::new(&f);
    assert_eq!(s.abort_split(PARENT).unwrap(), SplitOutcome::Committed);
    assert!(f.saw("shrink") && !f.saw("cancel"));
}
