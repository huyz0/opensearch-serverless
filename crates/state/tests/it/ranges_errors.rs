//! The range store's refusals: what a group that does not answer, answers
//! with the wrong kind of reply, or holds a register too big for the
//! buffer does to a caller (docs/specs/ebs-state-role AC-30).

use std::sync::Mutex;

use oss_blob::BlobError;
use oss_blob::state::StateStore;
use oss_state::command::{Query, Reply};
use oss_state::ranges::{Groups, ROOT, RangeStore};
use oss_state::wire::Request;

type Answer = Box<dyn FnMut(&Request) -> Option<Reply> + Send>;

// A root that names one range, group 2, and a range group that answers
// whatever the test says.
struct Stub {
    data: Mutex<Answer>,
    root_up: bool,
    draws: bool,
}

impl Groups for Stub {
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply> {
        if group != ROOT {
            return (self.data.lock().unwrap())(request);
        }
        if !self.root_up {
            return None;
        }
        match request {
            Request::Query(Query::List { .. }) => Some(Reply::Page {
                keys: vec![("ranges/".into(), 9)],
                truncated: false,
            }),
            Request::Query(Query::Get { .. }) => {
                Some(Reply::Value(Some((1, 2u64.to_le_bytes().to_vec()))))
            }
            _ => None,
        }
    }

    fn draw(&self) -> Option<u64> {
        self.draws.then_some(7)
    }

    fn start_child(&self, _: u64, _: u64) -> bool {
        false
    }
}

fn store(
    root_up: bool,
    draws: bool,
    f: impl FnMut(&Request) -> Option<Reply> + Send + 'static,
) -> RangeStore<Stub> {
    RangeStore::new(Stub {
        data: Mutex::new(Box::new(f)),
        root_up,
        draws,
    })
}

#[test]
fn a_register_too_big_for_the_buffer_is_refused_not_cut() {
    let s = store(true, true, |_| Some(Reply::Value(Some((1, vec![0; 10])))));
    let mut small = [0u8; 4];
    assert!(matches!(
        s.read("k", &mut small),
        Err(BlobError::InvalidArgument(_))
    ));
    let mut big = [0u8; 16];
    assert_eq!(s.read("k", &mut big).unwrap().unwrap().len, 10);
}

#[test]
fn a_reply_of_the_wrong_kind_is_unavailable_for_every_call() {
    let s = store(true, true, |_| Some(Reply::Done));
    let mut buf = [0u8; 8];
    assert!(matches!(s.read("k", &mut buf), Err(BlobError::Unavailable)));
    assert!(matches!(s.swap("k", 1, b"v"), Err(BlobError::Unavailable)));
    assert!(matches!(s.create("k", b"v"), Err(BlobError::Unavailable)));
    assert!(matches!(s.delete("k", 1), Err(BlobError::Unavailable)));
    assert!(matches!(s.range_of(2), Err(BlobError::Unavailable)));
}

#[test]
fn a_group_that_does_not_answer_is_unavailable() {
    let s = store(true, true, |_| None);
    let mut buf = [0u8; 8];
    assert!(matches!(s.read("k", &mut buf), Err(BlobError::Unavailable)));
    assert!(matches!(s.create("k", b"v"), Err(BlobError::Unavailable)));
    assert!(matches!(s.delete("k", 1), Err(BlobError::Unavailable)));
}

#[test]
fn no_random_draw_means_no_write_that_needs_one() {
    let s = store(true, false, |_| Some(Reply::Done));
    assert!(matches!(s.swap("k", 1, b"v"), Err(BlobError::Unavailable)));
    assert!(matches!(s.create("k", b"v"), Err(BlobError::Unavailable)));
}

#[test]
fn a_root_that_does_not_answer_leaves_the_map_unread() {
    let s = store(false, true, |_| Some(Reply::Done));
    let mut buf = [0u8; 8];
    assert!(matches!(s.read("k", &mut buf), Err(BlobError::Unavailable)));
    assert!(s.map_ids().is_err());
    assert!(s.map_holds(2).is_err());
}

#[test]
fn the_map_names_its_groups_and_a_range_that_keeps_saying_wrong_range_gives_up() {
    let s = store(true, true, |_| {
        Some(Reply::WrongRange {
            start: String::new(),
            end: None,
            epoch: 1,
        })
    });
    assert_eq!(s.map_ids().unwrap(), vec![2]);
    assert!(s.map_holds(2).unwrap());
    assert!(!s.map_holds(3).unwrap());
    let mut buf = [0u8; 8];
    assert!(matches!(s.read("k", &mut buf), Err(BlobError::Unavailable)));
    // The groups behind the store are reachable.
    assert!(s.groups().draw().is_some());
}
