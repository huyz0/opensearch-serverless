//! The repair walk for lines of indices on node disks
//! (docs/specs/ebs-accept, EA-v-b).

// ARITH: test counts and clock values are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use super::WalkRig;
use crate::ebs_repair::walk::MAX_EBS_NAMED;

/// A rig whose index `disk` is on node disks, the switch on.
fn rig(chunks: &[super::Chunk<'_>]) -> WalkRig {
    let walk = WalkRig::new(chunks);
    walk.ebs.store(true, Ordering::SeqCst);
    walk.copies.disks.lock().unwrap().push("disk".to_owned());
    walk
}

// docs/specs/ebs-accept AC-7
#[test]
fn with_the_repair_off_a_line_on_node_disks_is_copied_up_and_a_hybrid_one_cleared() {
    let walk = rig(&[(1, &[("d/0", Some("disk")), ("h/0", Some("logs"))])]);
    walk.on.store(false, Ordering::SeqCst);
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["disk:d/0"], "only the line on node disks");
    assert_eq!(
        walk.rig.records.clears.load(Ordering::SeqCst),
        0,
        "no clear-all"
    );
    assert!(walk.record.chunks.lock().unwrap().is_empty());
    assert_eq!(walk.pending(), 0);
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!((walked.copied, walked.hybrid_cleared), (1, 1));
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_line_on_node_disks_is_never_given_up_and_is_shown_waiting() {
    let walk = rig(&[(1, &[("d/0", Some("disk")), ("h/0", Some("logs"))])]);
    walk.give_up.store(5_000, Ordering::SeqCst);
    walk.copies
        .answers
        .lock()
        .unwrap()
        .insert("d/0".to_owned(), Err("fleet"));
    let repair = walk.repair();
    walk.lost(&repair);
    // Past the give-up time.
    walk.rig.now.fetch_add(10_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["disk:d/0"], "asked, never given up");
    assert_eq!(walk.pending(), 1, "the entry stays");
    let lines: Vec<_> = walk.record.chunks.lock().unwrap()[&1].clone();
    assert!(lines.iter().any(|(k, _)| k == "d/0"), "its line stays");
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!(walked.gave_up, 1, "the hybrid line only");
    assert_eq!(walked.ebs_waiting, 1);
    assert_eq!(walked.ebs_indices, BTreeSet::from(["disk".to_owned()]));
    assert_eq!(walked.waiting, BTreeMap::from([("fleet", 1)]));
    assert!(
        repair
            .stats()
            .json()
            .contains(r#""ebs_waiting":1,"graces_read":2,"in_grace":0,"ebs_indices":["disk"]"#),
        "{}",
        repair.stats().json()
    );
    // A retry reads no index again: its grace and mode are remembered.
    let reads = walk.copies.grace_reads.load(Ordering::SeqCst);
    walk.rig.now.fetch_add(20_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.copies.grace_reads.load(Ordering::SeqCst), reads);
    assert_eq!(
        repair.stats().walk.unwrap().gave_up,
        1,
        "still never given up"
    );
    // Copied once a holder takes it.
    walk.copies.answers.lock().unwrap().clear();
    // Past the backoff.
    walk.rig.now.fetch_add(20_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.pending(), 0);
    assert!(walk.record.chunks.lock().unwrap().is_empty());
    assert_eq!(repair.stats().walk.unwrap().ebs_waiting, 0);
}

// docs/specs/ebs-accept AC-7
#[test]
fn with_the_switch_on_an_unnamed_line_is_kept() {
    let walk = rig(&[(1, &[("w/0", None)]), (2, &[("h/0", Some("logs"))])]);
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(walk.pending(), 1, "the entry stays for the unnamed line");
    assert_eq!(
        walk.record
            .chunks
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        [1]
    );
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!((walked.unnamed, walked.ebs_waiting), (0, 1));
    assert!(walked.ebs_indices.is_empty(), "no name to show");
    walk.rig.now.fetch_add(3_600_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.pending(), 1, "kept past the give-up time");
}

// docs/specs/ebs-accept AC-7
#[test]
fn with_the_switch_and_the_repair_off_the_record_is_cleared_at_once() {
    let walk = WalkRig::new(&[(1, &[("w/0", None), ("d/0", Some("disk"))])]);
    walk.copies.disks.lock().unwrap().push("disk".to_owned());
    walk.on.store(false, Ordering::SeqCst);
    let repair = walk.repair();
    walk.lost(&repair);
    repair.tick();
    assert_eq!(
        walk.rig.records.clears.load(Ordering::SeqCst),
        1,
        "cleared at once"
    );
    assert!(walk.copied().is_empty());
    assert_eq!(repair.stats().walk, None);
}

// docs/specs/ebs-accept AC-7
#[test]
fn the_indices_shown_waiting_are_bounded() {
    let names: Vec<String> = (0..MAX_EBS_NAMED + 3).map(|n| format!("i{n:02}")).collect();
    let lines: Vec<(String, Option<&str>)> = names
        .iter()
        .map(|n| (format!("{n}u/0"), Some(n.as_str())))
        .collect();
    let lines: Vec<(&str, Option<&str>)> = lines.iter().map(|(k, i)| (k.as_str(), *i)).collect();
    let walk = rig(&[(1, &lines)]);
    for name in &names {
        walk.copies.disks.lock().unwrap().push(name.clone());
        walk.copies
            .answers
            .lock()
            .unwrap()
            .insert(format!("{name}u/0"), Err("fleet"));
    }
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!(walked.ebs_waiting, MAX_EBS_NAMED + 3);
    assert_eq!(walked.ebs_indices.len(), MAX_EBS_NAMED);
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_line_on_node_disks_in_its_grace_is_shown_waiting() {
    let walk = rig(&[(1, &[("d/0", Some("disk"))])]);
    walk.copies
        .graces
        .lock()
        .unwrap()
        .insert("disk".to_owned(), 10 * super::super::GRACE.unsigned_abs());
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert!(walk.copied().is_empty());
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!((walked.in_grace, walked.ebs_waiting), (1, 1));
}

// docs/specs/ebs-accept AC-7
#[test]
fn with_the_switch_off_and_the_repair_on_a_line_on_node_disks_is_still_never_given_up() {
    let walk = WalkRig::new(&[(1, &[("d/0", Some("disk"))])]);
    walk.copies.disks.lock().unwrap().push("disk".to_owned());
    walk.give_up.store(5_000, Ordering::SeqCst);
    walk.copies
        .answers
        .lock()
        .unwrap()
        .insert("d/0".to_owned(), Err("fleet"));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.rig.now.fetch_add(10_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.pending(), 1, "the entry stays");
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!((walked.gave_up, walked.ebs_waiting), (0, 1));
}

// docs/specs/ebs-accept AC-7
#[test]
fn with_the_switch_on_a_line_whose_index_cannot_be_read_is_kept_past_the_give_up_time() {
    let walk = rig(&[(1, &[("h/0", Some("logs"))])]);
    walk.give_up.store(5_000, Ordering::SeqCst);
    *walk.copies.unreadable.lock().unwrap() = true;
    let repair = walk.repair();
    walk.lost(&repair);
    walk.rig.now.fetch_add(10_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert!(walk.copied().is_empty());
    assert_eq!(walk.pending(), 1, "the entry stays");
    let walked = repair.stats().walk.expect("walk stats");
    assert_eq!((walked.gave_up, walked.ebs_waiting), (0, 1));
    assert_eq!(walked.waiting, BTreeMap::from([("error", 1)]));
}

// docs/specs/ebs-accept AC-8
#[test]
fn lines_a_start_dropped_are_copied_up_by_their_own_tick_never_the_repair_tick() {
    let walk = rig(&[]);
    let repair = walk.repair();
    let dir = oss_testkit::TempDir::new("relost-repair");
    let file = crate::ebs_repair::RelostFile::open(dir.path()).unwrap();
    assert!(file.keep(&[
        oss_format::holding_line("d/0", Some("disk")),
        oss_format::holding_line("h/0", Some("logs")),
    ]));
    repair.relost(std::sync::Arc::new(file));
    repair.tick();
    assert!(walk.copied().is_empty(), "the repair tick leaves them");
    repair.relost_tick();
    assert_eq!(walk.copied(), ["disk:d/0"], "only the line on node disks");
    let relost = repair.stats().relost.expect("a walk keeps the copy-up");
    assert_eq!((relost.kept, relost.hybrid, relost.waiting), (1, 1, 0));
    assert!(repair.stats().json().contains("\"relost\":{"));
}

// docs/specs/ebs-accept AC-8
#[test]
fn lines_a_start_dropped_wait_while_a_walk_drives_the_gates() {
    let walk = rig(&[(1, &[("u/0", Some("logs"))])]);
    *walk.copies.hold.lock().unwrap() = true;
    let repair = walk.repair();
    walk.lost(&repair);
    repair.tick();
    let dir = oss_testkit::TempDir::new("relost-walk");
    let file = crate::ebs_repair::RelostFile::open(dir.path()).unwrap();
    assert!(file.keep(&[oss_format::holding_line("d/0", Some("disk"))]));
    repair.relost(std::sync::Arc::new(file));
    repair.relost_tick();
    let relost = repair.stats().relost.expect("a walk keeps the copy-up");
    assert_eq!((relost.waiting, relost.kept), (1, 0), "waits for the walk");
    *walk.copies.hold.lock().unwrap() = false;
    walk.copies.held.notify_all();
    walk.settle(&repair);
    repair.relost_tick();
    assert_eq!(repair.stats().relost.map(|r| r.kept), Some(1));
}

// docs/specs/ebs-accept AC-8
#[test]
fn no_walk_starts_while_a_relost_pass_drives_the_gates() {
    let walk = rig(&[(1, &[("u/0", Some("logs"))])]);
    *walk.copies.hold.lock().unwrap() = true;
    let repair = walk.repair();
    let dir = oss_testkit::TempDir::new("relost-first");
    let file = crate::ebs_repair::RelostFile::open(dir.path()).unwrap();
    assert!(file.keep(&[oss_format::holding_line("d/0", Some("disk"))]));
    repair.relost(std::sync::Arc::new(file));
    std::thread::scope(|scope| {
        let pass = scope.spawn(|| repair.relost_tick());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while walk.copies.entered.load(Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < end, "the pass never copied");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        walk.lost(&repair);
        repair.tick();
        let walked = repair.state.lock().unwrap().job.is_some();
        *walk.copies.hold.lock().unwrap() = false;
        walk.copies.held.notify_all();
        pass.join().unwrap();
        assert!(!walked, "the walk waits for the pass");
    });
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["disk:d/0", "logs:u/0"]);
}

// docs/specs/ebs-accept AC-8
#[test]
fn with_the_walk_and_the_switch_off_dropped_lines_wait() {
    let walk = rig(&[]);
    walk.ebs.store(false, Ordering::SeqCst);
    walk.on.store(false, Ordering::SeqCst);
    let repair = walk.repair();
    let dir = oss_testkit::TempDir::new("relost-off");
    let file = crate::ebs_repair::RelostFile::open(dir.path()).unwrap();
    assert!(file.keep(&[oss_format::holding_line("d/0", Some("disk"))]));
    repair.relost(std::sync::Arc::new(file));
    repair.relost_tick();
    assert!(walk.copied().is_empty());
    walk.ebs.store(true, Ordering::SeqCst);
    repair.relost_tick();
    assert_eq!(walk.copied(), ["disk:d/0"]);
}
