//! The writer role over a limiter, with some shards forwarded to another
//! node (docs/adr/0102 forwarded-group accounting).

use oss_writer::bulk::{ItemResult, Owner};
use oss_writer::mapping::Mapping;

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use super::writer_role::{Cluster, Rig, bulk, docs, info, limited, puts, written};

/// What a rig's routes do beyond answering for one shard: `remote` shards go
/// to node `n2`; `shards` is what `index` answers (0 is one); `running`
/// counts forwards in flight and their peak; `meet` makes a forward wait
/// (up to 2 s) for that many to be in flight at once.
#[derive(Default)]
pub(super) struct Mixed {
    pub(super) remote: Mutex<BTreeSet<u32>>,
    pub(super) shards: Mutex<u32>,
    pub(super) running: Mutex<(usize, usize)>,
    pub(super) meet: Mutex<usize>,
}

impl Mixed {
    pub(super) fn shard_count(&self) -> u32 {
        (*self.shards.lock().expect("lock")).max(1)
    }

    pub(super) fn owner(&self, shard: u32) -> Owner {
        if self.remote.lock().expect("lock").contains(&shard) {
            Owner::Node("n2".into())
        } else {
            Owner::Local
        }
    }
}

impl Cluster {
    pub(super) fn rendezvous(&self) {
        let meet = *self.mixed.meet.lock().expect("lock");
        if meet > 0 {
            {
                let mut running = self.mixed.running.lock().expect("lock");
                running.0 = running.0.saturating_add(1);
                running.1 = running.1.max(running.0);
            }
            let began = std::time::Instant::now();
            while self.mixed.running.lock().expect("lock").0 < meet
                && began.elapsed() < Duration::from_secs(2)
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            // Every forward has met the others (or timed out) before any leaves.
            std::thread::sleep(Duration::from_millis(20));
            let mut running = self.mixed.running.lock().expect("lock");
            running.0 = running.0.saturating_sub(1);
        }
    }
}

fn open_local_of_mixed(r: &Rig) {
    *r.cluster.mixed.shards.lock().expect("lock") = 8;
    r.cluster.mixed.remote.lock().expect("lock").extend(4..8);
    let local = info("logs", 8);
    for s in 0..4 {
        r.role
            .open_shard(
                &local,
                s,
                3,
                Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"),
            )
            .expect("opens");
    }
}

// docs/adr/0102 limiter: only a local group takes the limiter's room, so
// groups bound for other nodes run together even when the limiter has none.
#[test]
fn forwarded_groups_run_together_under_a_limiter_with_no_room_and_local_ones_are_refused() {
    let (r, limiter) = limited(1);
    open_local_of_mixed(&r);
    *r.cluster.mixed.meet.lock().expect("lock") = 4;
    let held = limiter.admit(0).expect("the slot");
    let before = puts(&r);
    let items = bulk(&r, "logs", &docs((0..64).map(|d| format!("k{d:02}"))));
    assert_eq!(items.len(), 64);
    let forwarded = r.cluster.forwarded.lock().expect("lock").clone();
    assert_eq!(
        forwarded.len(),
        4,
        "one forward a remote shard: {forwarded:?}"
    );
    let sent: usize = forwarded.iter().map(|f| f.2).sum();
    assert_eq!(
        written(&items),
        sent,
        "the forwarded items are the written ones"
    );
    assert!(sent > 0 && sent < 64, "a mixed bulk: {sent} forwarded");
    for item in &items {
        if let ItemResult::Failed { status, .. } = &item.result {
            assert_eq!(*status, 429, "a local group the limiter had no room for");
        }
    }
    assert_eq!(
        r.cluster.mixed.running.lock().expect("lock").1,
        4,
        "the four forwarded groups ran at once"
    );
    assert_eq!(puts(&r), before, "nothing logged here");
    drop(held);
}

// docs/adr/0102 limiter: a mixed bulk over a limit of one lands every item,
// local and forwarded: its local groups wait for the one slot in turn rather
// than being refused by each other. Every slot is given back.
#[test]
fn a_mixed_bulk_over_a_limit_of_one_lands_every_item_and_gives_the_slot_back() {
    let (r, limiter) = limited(1);
    open_local_of_mixed(&r);
    let items = bulk(&r, "logs", &docs((0..64).map(|d| format!("k{d:02}"))));
    assert_eq!(items.len(), 64);
    assert_eq!(written(&items), 64, "no group refused by its own bulk");
    assert_eq!(r.cluster.forwarded.lock().expect("lock").len(), 4);
    assert_eq!(limiter.stats().refused, 0);
    assert_eq!(limiter.stats().in_flight, 0, "the slot is given back");
}
