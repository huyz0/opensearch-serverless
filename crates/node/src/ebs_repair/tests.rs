//! `#[cfg(test)]` scripted tests of the repair coordinator
//! (docs/specs/ebs-repair), over a fleet and records held in memory.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use oss_cluster::holdings::Cleared;
use oss_cluster::holdings::pending::Added;

mod retries;
mod walk;

const GRACE: i64 = 60_000;
const START: i64 = 1_000_000;

fn lease(id: &str, eph: &str, expires: i64) -> NodeLease {
    let mut lease = NodeLease::new(id, eph, "127.0.0.1:1", expires);
    lease.set_roles(["search".to_owned()]);
    lease
}

fn dead(id: &str, eph: &str, expires: i64) -> DeadLease {
    DeadLease {
        node_id: id.to_owned(),
        ephemeral_id: eph.to_owned(),
        expires_at_millis: expires,
        revoked: false,
    }
}

#[derive(Default)]
struct FakeFleet {
    live: Mutex<Vec<NodeLease>>,
    dead: Mutex<Vec<DeadLease>>,
    leases: Mutex<HashMap<String, NodeLease>>,
    reads: AtomicUsize,
    fail_reads: AtomicBool,
}

impl Fleet for Arc<FakeFleet> {
    fn live(&self) -> Arc<[NodeLease]> {
        self.live.lock().unwrap().clone().into()
    }

    fn dead(&self) -> Vec<DeadLease> {
        self.dead.lock().unwrap().clone()
    }

    fn lease(&self, node: &str) -> Result<Option<NodeLease>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail_reads.load(Ordering::SeqCst) {
            return Err("planted".to_owned());
        }
        Ok(self.leases.lock().unwrap().get(node).cloned())
    }
}

#[derive(Default)]
struct FakeRecords {
    owners: Mutex<HashMap<String, String>>,
    pending: Mutex<Vec<PendingRepair>>,
    owner_reads: AtomicUsize,
    pending_reads: AtomicUsize,
    full: AtomicBool,
    fail_clear: AtomicBool,
    fail_remove: AtomicBool,
    adds: AtomicUsize,
    clears: AtomicUsize,
    /// The answer of the next add, when set: `Present` with nothing added.
    present_next: AtomicBool,
    cleared: Mutex<Vec<(String, String)>>,
}

impl Records for Arc<FakeRecords> {
    fn owner(&self, node: &str) -> Result<Option<String>, String> {
        self.owner_reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.owners.lock().unwrap().get(node).cloned())
    }

    fn pending(&self) -> Result<Vec<PendingRepair>, String> {
        self.pending_reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.pending.lock().unwrap().clone())
    }

    fn add(&self, entry: &PendingRepair) -> Result<Added, String> {
        self.adds.fetch_add(1, Ordering::SeqCst);
        if self.present_next.swap(false, Ordering::SeqCst) {
            return Ok(Added::Present);
        }
        let mut pending = self.pending.lock().unwrap();
        if pending.contains(entry) {
            return Ok(Added::Present);
        }
        if self.full.load(Ordering::SeqCst) {
            return Ok(Added::Full);
        }
        pending.retain(|p| p.node_id != entry.node_id);
        pending.push(entry.clone());
        Ok(Added::Added)
    }

    fn remove(&self, node: &str, ephemeral: &str) -> Result<(), String> {
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err("planted".to_owned());
        }
        self.pending
            .lock()
            .unwrap()
            .retain(|p| !(p.node_id == node && p.ephemeral_id == ephemeral));
        Ok(())
    }

    fn clear(&self, node: &str, dead: &str) -> Result<Cleared, String> {
        self.clears.fetch_add(1, Ordering::SeqCst);
        if self.fail_clear.load(Ordering::SeqCst) {
            return Err("planted".to_owned());
        }
        let mut owners = self.owners.lock().unwrap();
        if owners.get(node).is_some_and(|o| o != dead) {
            return Ok(Cleared {
                live: true,
                ..Cleared::default()
            });
        }
        owners.remove(node);
        self.cleared
            .lock()
            .unwrap()
            .push((node.to_owned(), dead.to_owned()));
        Ok(Cleared {
            deleted: 3,
            kept: 0,
            live: false,
        })
    }
}

struct Rig {
    fleet: Arc<FakeFleet>,
    records: Arc<FakeRecords>,
    now: Arc<AtomicI64>,
}

impl Rig {
    /// Live nodes `ids` (each `<id>` with process `e-<id>`), leases run
    /// out a lifetime after START.
    fn new(ids: &[&str]) -> Self {
        let fleet = Arc::new(FakeFleet::default());
        *fleet.live.lock().unwrap() = ids
            .iter()
            .map(|id| lease(id, &format!("e-{id}"), START + 100 * GRACE))
            .collect();
        Self {
            fleet,
            records: Arc::new(FakeRecords::default()),
            now: Arc::new(AtomicI64::new(START)),
        }
    }

    fn repair(&self, id: &str) -> Repair {
        let now = Arc::clone(&self.now);
        Repair::new(
            id,
            Seams {
                fleet: Box::new(Arc::clone(&self.fleet)),
                records: Box::new(Arc::clone(&self.records)),
                now: Box::new(move || now.load(Ordering::SeqCst)),
                grace: Box::new(|| GRACE),
            },
        )
    }

    /// Node `id` is lost: gone from the live view, its lease dead in it.
    fn lose(&self, id: &str) {
        self.now.store(START + 20, Ordering::SeqCst);
        self.fleet.live.lock().unwrap().retain(|l| l.node_id != id);
        let eph = format!("e-{id}");
        self.fleet
            .dead
            .lock()
            .unwrap()
            .push(dead(id, &eph, START + 10));
        self.fleet
            .leases
            .lock()
            .unwrap()
            .insert(id.to_owned(), lease(id, &eph, START + 10));
    }

    fn own(&self, id: &str) {
        self.records
            .owners
            .lock()
            .unwrap()
            .insert(id.to_owned(), format!("e-{id}"));
    }

    fn live(&self) -> Vec<NodeLease> {
        self.fleet.live.lock().unwrap().clone()
    }
}

#[test]
fn the_winner_is_one_live_search_node_whatever_the_order_never_the_lost_one() {
    let mut live = vec![
        lease("a", "ea", START + 60_000),
        lease("b", "eb", START + 60_000),
        lease("c", "ec", START + 60_000),
    ];
    let first = winner("x", &live, START).map(str::to_owned);
    live.reverse();
    assert_eq!(winner("x", &live, START).map(str::to_owned), first);
    assert!(first.is_some());
    // The lost node itself, a revoked lease, one run out and a node without
    // the search role never win.
    let mut ingest = NodeLease::new("i", "ei", "127.0.0.1:1", START + 60_000);
    ingest.set_roles(["ingest".to_owned()]);
    let mut revoked = lease("r", "er", START + 60_000);
    revoked.revoked = true;
    let only = [
        lease("x", "ex", START + 60_000),
        ingest,
        revoked,
        lease("o", "eo", START - 1),
    ];
    assert_eq!(winner("x", &only, START), None);
}

// docs/specs/ebs-repair AC-4
#[test]
fn only_the_winner_probes_once_a_lost_process_and_adds_it_when_it_owns_the_record() {
    let rig = Rig::new(&["a", "b", "c", "x"]);
    rig.own("x");
    let repairs: Vec<Repair> = ["a", "b", "c"].iter().map(|id| rig.repair(id)).collect();
    for r in &repairs {
        r.tick();
    }
    rig.lose("x");
    let win = winner("x", &rig.live(), START).unwrap().to_owned();
    for _ in 0..3 {
        for r in &repairs {
            r.tick();
        }
    }
    assert_eq!(
        rig.records.owner_reads.load(Ordering::SeqCst),
        1,
        "one probe"
    );
    assert_eq!(
        *rig.records.pending.lock().unwrap(),
        vec![PendingRepair {
            node_id: "x".to_owned(),
            ephemeral_id: "e-x".to_owned(),
            dead_since: START + 10,
        }]
    );
    for (id, r) in ["a", "b", "c"].iter().zip(&repairs) {
        let stats = r.stats();
        assert_eq!(stats.added, u64::from(*id == win), "{id}");
        assert_eq!(stats.coordinated, usize::from(*id == win), "{id}");
    }
}

// docs/specs/ebs-repair AC-4
#[test]
fn an_absent_record_or_another_owner_adds_nothing() {
    for owner in [None, Some("e-later")] {
        let rig = Rig::new(&["a", "x"]);
        if let Some(owner) = owner {
            rig.records
                .owners
                .lock()
                .unwrap()
                .insert("x".to_owned(), owner.to_owned());
        }
        let repair = rig.repair("a");
        repair.tick();
        rig.lose("x");
        repair.tick();
        repair.tick();
        assert_eq!(rig.records.owner_reads.load(Ordering::SeqCst), 1);
        assert!(rig.records.pending.lock().unwrap().is_empty(), "{owner:?}");
    }
}

// docs/specs/ebs-repair AC-5
#[test]
fn an_entry_waits_its_grace_then_reads_the_lease_once_clears_and_is_removed() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    rig.lose("x");
    repair.tick();
    rig.now.store(START + 10 + GRACE - 1, Ordering::SeqCst);
    repair.tick();
    assert_eq!(rig.fleet.reads.load(Ordering::SeqCst), 0, "in its grace");
    assert_eq!(repair.stats().waiting, 1);
    rig.now.store(START + 10 + GRACE, Ordering::SeqCst);
    repair.tick();
    assert_eq!(rig.fleet.reads.load(Ordering::SeqCst), 1, "one lease read");
    assert_eq!(
        *rig.records.cleared.lock().unwrap(),
        vec![("x".to_owned(), "e-x".to_owned())]
    );
    assert!(rig.records.pending.lock().unwrap().is_empty());
    let stats = repair.stats();
    assert_eq!(
        (stats.cleared, stats.chunks_deleted, stats.pending),
        (1, 3, 0)
    );
    repair.tick();
    assert_eq!(rig.fleet.reads.load(Ordering::SeqCst), 1, "nothing more");
}

// docs/specs/ebs-repair AC-5
#[test]
fn a_pruned_lease_counts_as_dead_and_a_live_one_is_a_revival() {
    for revived in [false, true] {
        let rig = Rig::new(&["a", "x"]);
        rig.own("x");
        let repair = rig.repair("a");
        repair.tick();
        rig.lose("x");
        repair.tick();
        rig.now.store(START + 10 + GRACE, Ordering::SeqCst);
        if revived {
            // A new process holds the id; the view has not seen it yet.
            rig.fleet
                .leases
                .lock()
                .unwrap()
                .insert("x".to_owned(), lease("x", "e-new", START + 10 * GRACE));
        } else {
            rig.fleet.leases.lock().unwrap().remove("x");
        }
        repair.tick();
        assert_eq!(rig.records.cleared.lock().unwrap().is_empty(), revived);
        assert!(rig.records.pending.lock().unwrap().is_empty(), "ended");
        assert_eq!(repair.stats().revived, u64::from(revived));
    }
}

// docs/specs/ebs-repair AC-5
#[test]
fn a_record_another_process_claimed_is_left_and_the_entry_ends() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    rig.lose("x");
    repair.tick();
    rig.records
        .owners
        .lock()
        .unwrap()
        .insert("x".to_owned(), "e-new".to_owned());
    rig.now.store(START + 10 + GRACE, Ordering::SeqCst);
    repair.tick();
    assert!(rig.records.cleared.lock().unwrap().is_empty());
    assert!(rig.records.pending.lock().unwrap().is_empty());
    assert_eq!(repair.stats().revived, 1);
}

#[test]
fn a_lease_the_view_still_lists_after_it_ran_out_is_a_loss() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    // Listed live, but run out: no refresh has reported it dead yet.
    for l in rig.fleet.live.lock().unwrap().iter_mut() {
        if l.node_id == "x" {
            l.expires_at_millis = START + 10;
        }
    }
    rig.now.store(START + 20, Ordering::SeqCst);
    repair.tick();
    assert_eq!(rig.records.pending.lock().unwrap().len(), 1);
    rig.now.store(START + 10 + GRACE, Ordering::SeqCst);
    repair.tick();
    assert_eq!(rig.records.cleared.lock().unwrap().len(), 1);
}

#[test]
fn the_register_is_read_at_start_on_a_first_sighting_and_when_members_change_only() {
    let rig = Rig::new(&["a", "b"]);
    let repair = rig.repair("a");
    repair.tick();
    repair.tick();
    assert_eq!(
        rig.records.pending_reads.load(Ordering::SeqCst),
        1,
        "at start"
    );
    rig.fleet
        .live
        .lock()
        .unwrap()
        .push(lease("c", "e-c", START + 60_000));
    repair.tick();
    repair.tick();
    assert_eq!(
        rig.records.pending_reads.load(Ordering::SeqCst),
        2,
        "a join"
    );
    // Another node's entry, then the coordinator found here at the re-read
    // a death prompts.
    rig.records.pending.lock().unwrap().push(PendingRepair {
        node_id: "y".to_owned(),
        ephemeral_id: "e-y".to_owned(),
        dead_since: START,
    });
    rig.fleet.dead.lock().unwrap().push(dead("z", "e-z", START));
    repair.tick();
    repair.tick();
    assert_eq!(
        rig.records.pending_reads.load(Ordering::SeqCst),
        3,
        "a death"
    );
    assert_eq!(repair.stats().pending, 1);
}

#[test]
fn the_stats_render_as_one_json_object() {
    let stats = RepairStats {
        pending: 2,
        cleared: 1,
        ..RepairStats::default()
    };
    assert_eq!(
        stats.json(),
        "{\"pending\":2,\"coordinated\":0,\"waiting\":0,\"waiting_room\":0,\"probed\":0,\
         \"added\":0,\"cleared\":1,\"revived\":0,\"chunks_deleted\":0,\"chunks_kept\":0,\"errors\":0}"
    );
}
