//! `#[cfg(test)]` tests of how the repair retries, waits for room and
//! finds nodes that left the view (docs/specs/ebs-repair).

use super::*;

#[test]
fn a_failed_clear_backs_off_and_a_failed_removal_is_retried_alone() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    rig.lose("x");
    repair.tick();
    let due = START + 10 + GRACE;
    rig.now.store(due, Ordering::SeqCst);
    rig.records.fail_clear.store(true, Ordering::SeqCst);
    repair.tick();
    repair.tick();
    assert_eq!(rig.records.clears.load(Ordering::SeqCst), 1, "backed off");
    assert_eq!(rig.records.pending.lock().unwrap().len(), 1);
    rig.records.fail_clear.store(false, Ordering::SeqCst);
    rig.records.fail_remove.store(true, Ordering::SeqCst);
    rig.now.store(due + 10_000, Ordering::SeqCst);
    repair.tick();
    assert_eq!(
        rig.records.clears.load(Ordering::SeqCst),
        2,
        "tried after the wait"
    );
    repair.tick();
    repair.tick();
    assert_eq!(
        rig.records.clears.load(Ordering::SeqCst),
        2,
        "only the removal again"
    );
    assert_eq!(rig.fleet.reads.load(Ordering::SeqCst), 2);
    rig.records.fail_remove.store(false, Ordering::SeqCst);
    repair.tick();
    assert!(rig.records.pending.lock().unwrap().is_empty());
    assert_eq!(repair.stats().cleared, 1);
}

#[test]
fn a_present_answer_is_coordinated_like_an_add() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    // The swap applied, its answer lost: the retry finds the entry there.
    rig.records.pending.lock().unwrap().push(PendingRepair {
        node_id: "x".to_owned(),
        ephemeral_id: "e-x".to_owned(),
        dead_since: START + 10,
    });
    rig.records.present_next.store(true, Ordering::SeqCst);
    rig.fleet.live.lock().unwrap().retain(|l| l.node_id != "x");
    rig.now.store(START + 20, Ordering::SeqCst);
    rig.fleet
        .dead
        .lock()
        .unwrap()
        .push(dead("x", "e-x", START + 10));
    rig.fleet
        .leases
        .lock()
        .unwrap()
        .insert("x".to_owned(), lease("x", "e-x", START + 10));
    // The register was read before the entry was there.
    *rig.records.pending.lock().unwrap() = Vec::new();
    repair.tick();
    assert_eq!(repair.stats().coordinated, 1);
    rig.now.store(START + 10 + GRACE, Ordering::SeqCst);
    repair.tick();
    assert_eq!(rig.records.cleared.lock().unwrap().len(), 1);
}

#[test]
fn the_lost_process_back_in_the_view_ends_its_entry_with_no_lease_read() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    rig.lose("x");
    repair.tick();
    assert_eq!(rig.records.pending.lock().unwrap().len(), 1);
    rig.fleet
        .live
        .lock()
        .unwrap()
        .push(lease("x", "e-x", START + 100 * GRACE));
    repair.tick();
    assert!(rig.records.pending.lock().unwrap().is_empty());
    assert_eq!(rig.fleet.reads.load(Ordering::SeqCst), 0);
    assert!(rig.records.cleared.lock().unwrap().is_empty());
    assert_eq!(repair.stats().revived, 1);
}

#[test]
fn a_departure_whose_read_failed_is_tried_again() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    rig.fleet.live.lock().unwrap().retain(|l| l.node_id != "x");
    rig.fleet.fail_reads.store(true, Ordering::SeqCst);
    rig.now.store(START + 5, Ordering::SeqCst);
    repair.tick();
    assert!(rig.records.pending.lock().unwrap().is_empty());
    rig.fleet.fail_reads.store(false, Ordering::SeqCst);
    repair.tick();
    assert_eq!(rig.records.pending.lock().unwrap().len(), 1);
    repair.tick();
    assert_eq!(
        rig.fleet.reads.load(Ordering::SeqCst),
        2,
        "settled: no more reads"
    );
}

#[test]
fn a_full_register_keeps_the_entry_waiting_and_adds_it_once_there_is_room() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    rig.records.full.store(true, Ordering::SeqCst);
    let repair = rig.repair("a");
    repair.tick();
    rig.lose("x");
    repair.tick();
    repair.tick();
    repair.tick();
    assert_eq!(repair.stats().waiting_room, 1);
    assert_eq!(
        rig.records.adds.load(Ordering::SeqCst),
        1,
        "no retry while full"
    );
    rig.records.full.store(false, Ordering::SeqCst);
    // Room is seen at a re-read of the register (here: another death).
    rig.fleet.dead.lock().unwrap().push(dead("z", "e-z", START));
    repair.tick();
    assert_eq!(repair.stats().waiting_room, 0);
    assert_eq!(rig.records.pending.lock().unwrap().len(), 1);
    // x's owner once, then z's: x is not probed again.
    assert_eq!(rig.records.owner_reads.load(Ordering::SeqCst), 2);
}

#[test]
fn a_node_that_leaves_the_view_without_a_dead_lease_is_read_once() {
    let rig = Rig::new(&["a", "x"]);
    rig.own("x");
    let repair = rig.repair("a");
    repair.tick();
    // A clean leave: the lease is gone, and the record still has an owner.
    rig.fleet.live.lock().unwrap().retain(|l| l.node_id != "x");
    rig.now.store(START + 5, Ordering::SeqCst);
    repair.tick();
    repair.tick();
    assert_eq!(rig.fleet.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        *rig.records.pending.lock().unwrap(),
        vec![PendingRepair {
            node_id: "x".to_owned(),
            ephemeral_id: "e-x".to_owned(),
            dead_since: START + 5,
        }]
    );
}
