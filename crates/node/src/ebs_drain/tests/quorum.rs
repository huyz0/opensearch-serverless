//! docs/specs/ebs-drain-quorum AC-3: a drain leaves other writers' quorum
//! logs at its start and says drained only once none of their epochs held
//! here is open.

use std::sync::{OnceLock, Weak};

use super::*;
use crate::ebs_drain::QuorumHeld;

/// Open epochs answered in turn (the last one repeats), each call after
/// the first recording the drain's status as the route would answer it.
#[derive(Default)]
struct FakeQuorum {
    open: Mutex<VecDeque<usize>>,
    left: AtomicUsize,
    drain: OnceLock<Weak<Evacuation>>,
    seen: Mutex<Vec<String>>,
}

impl QuorumHeld for FakeQuorum {
    fn leave(&self) {
        self.left.fetch_add(1, Ordering::SeqCst);
    }

    fn open_foreign(&self) -> usize {
        if let Some(drain) = self.drain.get().and_then(Weak::upgrade) {
            self.seen
                .lock()
                .expect("seen")
                .push(drain.status().to_json(true));
        }
        let mut open = self.open.lock().expect("open");
        if open.len() > 1 {
            open.pop_front().unwrap_or(0)
        } else {
            open.front().copied().unwrap_or(0)
        }
    }
}

// docs/specs/ebs-drain-quorum AC-3
#[test]
fn a_drain_waits_for_other_writers_open_epochs_once_nothing_is_held() {
    let record: Arc<FakeRecord> = Arc::default();
    let run = drain(
        &FakeHeld::with(&[]),
        FakeQuiet::quiet(),
        &FakeCommits::with(&[]),
        &record,
        &Link::confirming(),
        (2, 2),
        true,
    );
    let quorum = Arc::new(FakeQuorum {
        open: Mutex::new(VecDeque::from([2, 1, 0])),
        ..FakeQuorum::default()
    });
    quorum.drain.set(Arc::downgrade(&run.drain)).ok();
    assert!(
        run.drain
            .set_quorum(Arc::clone(&quorum) as Arc<dyn QuorumHeld>)
    );
    run.drain.run();
    assert_eq!(quorum.left.load(Ordering::SeqCst), 1, "left once, at start");
    assert_eq!(run.drain.status().phase, Phase::Drained);
    assert_eq!(record.calls.load(Ordering::SeqCst), 1);
    let seen = quorum.seen.lock().expect("seen").clone();
    // Read three times: the first before any wait, then after each.
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen[0].contains(r#""waiting":{}"#), "{}", seen[0]);
    for (json, open) in seen.iter().skip(1).zip([2, 1]) {
        assert!(json.contains(r#""drained":false"#), "{json}");
        assert!(
            json.contains(&format!(r#""waiting":{{"quorum":{open}}}"#)),
            "{json}"
        );
    }
    assert_eq!(run.slept.lock().expect("slept").len(), 2, "waited twice");
}

// docs/specs/ebs-drain-quorum AC-3
#[test]
fn held_shards_go_first_and_the_quorum_is_not_read_meanwhile() {
    let link = Link::confirming();
    let (run, held, _) = one(vec![commit(1, 5)], &link);
    let quorum = Arc::new(FakeQuorum {
        open: Mutex::new(VecDeque::from([0])),
        ..FakeQuorum::default()
    });
    quorum.drain.set(Arc::downgrade(&run.drain)).ok();
    run.drain
        .set_quorum(Arc::clone(&quorum) as Arc<dyn QuorumHeld>);
    run.drain.run();
    assert_eq!(run.drain.status().phase, Phase::Drained);
    assert!(held.held_shards().is_empty());
    let seen = quorum.seen.lock().expect("seen").clone();
    assert_eq!(seen.len(), 1, "read once, after the shard went: {seen:?}");
    assert!(seen[0].contains(r#""released":1"#), "{}", seen[0]);
}
