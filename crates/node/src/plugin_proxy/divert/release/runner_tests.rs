//! Tests of the release runner against a fake stock cluster and a fake
//! catalog. A test file under `#[cfg(test)]`.

use std::sync::atomic::Ordering;

use super::super::java_index::JavaIndex;
use super::super::record::{self, Step};
use super::fakes::{BASE, Rig};
use super::{Ended, Java, run, start};

const WHO: (&str, &str, &str) = ("n1-a", "r9", "stock/");

#[test]
fn a_release_marks_blocks_copies_clears_the_mark_and_creates() {
    let rig = Rig::new();
    let now = || rig.clock.get();
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    assert_eq!(
        rig.local.created.borrow().as_slice(),
        [("logs".into(), true)]
    );
    assert_eq!(
        rig.java.marked(),
        None,
        "nothing in Java changes at the start"
    );
    assert_eq!(run(&ports, held), Ended::Created);
    assert_eq!(rig.local.copied.borrow().as_slice(), [0, 1]);
    assert_eq!(
        rig.local.created.borrow().as_slice(),
        [("logs".into(), true), ("logs".into(), false)]
    );
    assert_eq!(rig.java.marked(), None, "the mark is cleared");
    let calls = rig.java.calls();
    let at = |call: &str| calls.iter().position(|c| c == call).expect(call);
    assert!(at("mark U:r9") < at("block"));
    assert!(at("block") < at("mark -"));
    assert!(rig.local.reclaimed.borrow().is_empty());
    let kept = rig.record().expect("kept for the Java delete");
    assert_eq!((kept.step, kept.landed), (Step::Created, 2));
    assert_eq!(kept.versions, Some([1, 3, 1]), "planned once blocked");
}

#[test]
fn every_refusal_is_found_at_once_and_nothing_is_recorded() {
    let rig = Rig::new();
    if let Some(index) = rig.java.index.lock().expect("lock").as_mut() {
        index.aliases.push("a".into());
    }
    rig.java
        .refusals
        .lock()
        .expect("lock")
        .push("the stock cluster runs the security plugin".into());
    rig.java.primaries.lock().expect("lock")[1].started = false;
    rig.local.holds.set(true);
    let now = || rig.clock.get();
    let why = start(&rig.ports(&now), "logs", WHO).expect_err("refused");
    for part in [
        "has aliases",
        "security plugin",
        "primary not started",
        "already in this cluster's catalog",
    ] {
        assert!(why.contains(part), "{part} in {why}");
    }
    assert_eq!(rig.record(), None);
    assert!(rig.java.calls().iter().all(|c| !c.starts_with("mark")));

    let rig = Rig::new();
    *rig.local.refuse_dry.borrow_mut() = Some("the mapping is refused".into());
    rig.java.primaries.lock().expect("lock").pop();
    let why = start(&rig.ports(&now_of(&rig)), "logs", WHO).expect_err("refused");
    assert!(why.contains("the mapping is refused"), "{why}");
    assert!(
        why.contains("primary not started"),
        "a missing primary: {why}"
    );

    let rig = Rig::new();
    *rig.java.index.lock().expect("lock") = None;
    let why = start(&rig.ports(&now_of(&rig)), "logs", WHO).expect_err("refused");
    assert!(why.contains("holds no index"), "{why}");
}

fn now_of(rig: &Rig) -> impl Fn() -> u64 + '_ {
    || rig.clock.get()
}

#[test]
fn a_name_is_released_once_at_a_time() {
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let _held = start(&ports, "logs", WHO).expect("starts");
    let why = start(&ports, "logs", ("n2-b", "r10", "stock/")).expect_err("recorded");
    assert!(why.contains("already recorded"), "{why}");
}

#[test]
fn a_shard_holding_documents_the_base_never_published_gives_up() {
    let rig = Rig::new();
    rig.local.unpublished.borrow_mut().extend([0, 1]);
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    let Ended::GaveUp(why) = run(&ports, held) else {
        panic!("gives up");
    };
    assert!(
        why.contains("shard [0]") && why.contains("never published"),
        "{why}"
    );
    assert_eq!(
        rig.local.reclaimed.borrow().as_slice(),
        [("logs".into(), 2)]
    );
    assert_eq!(rig.java.marked(), None);
    assert_eq!(rig.record(), None, "the record is deleted");
    assert_eq!(rig.local.created.borrow().len(), 1, "only the dry create");

    // An empty shard never published lands nothing and passes.
    let rig = Rig::new();
    rig.local.unpublished.borrow_mut().push(1);
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    assert_eq!(run(&ports, held), Ended::Created);
}

#[test]
fn a_change_in_java_during_the_release_gives_up() {
    let rig = Rig::new();
    *rig.java.on_block.lock().expect("lock") = Some(Box::new(|i: &mut JavaIndex| {
        i.uuid = "V".into();
    }));
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    let Ended::GaveUp(why) = run(&ports, held) else {
        panic!("gives up");
    };
    assert!(why.contains("not the released [U]"), "{why}");
    assert!(rig.local.copied.borrow().is_empty());
    // Java's shard count of another uuid is not this release's: the shard
    // being copied is reclaimed too.
    assert_eq!(
        rig.local.reclaimed.borrow().as_slice(),
        [("logs".into(), 1)]
    );

    // A mapping change after the copy: the versions no longer match.
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let mut held = start(&ports, "logs", WHO).expect("starts");
    Java::mark(&rig.java, Some("U:r9")).expect("marks");
    Java::block(&rig.java).expect("blocks");
    held.plan(&rig.store, BASE, [1, 3, 1], 9_000)
        .expect("plans");
    held.renew(&rig.store, BASE, (Step::Copied, 2), 9_000)
        .expect("copied");
    if let Some(index) = rig.java.index.lock().expect("lock").as_mut() {
        index.versions[0] = 2;
    }
    let Ended::GaveUp(why) = run(&ports, held) else {
        panic!("gives up");
    };
    assert!(why.contains("changed its mapping"), "{why}");
    assert_eq!(rig.local.created.borrow().len(), 1, "only the dry create");
    assert_eq!(
        rig.local.reclaimed.borrow().as_slice(),
        [("logs".into(), 2)]
    );

    // The write block lost before the copy.
    let rig = Rig::new();
    *rig.java.on_block.lock().expect("lock") = Some(Box::new(|i: &mut JavaIndex| {
        i.write_block = false;
    }));
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    let Ended::GaveUp(why) = run(&ports, held) else {
        panic!("gives up");
    };
    assert!(why.contains("lost its write block"), "{why}");
}

#[test]
fn a_mark_java_does_not_acknowledge_gives_up_and_keeps_the_record_to_retry() {
    let rig = Rig::new();
    rig.java.fail_mark.store(true, Ordering::Relaxed);
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    let Ended::Stuck(why) = run(&ports, held) else {
        panic!("cannot clear the mark either");
    };
    assert!(why.contains("clearing the mark failed"), "{why}");
    let kept = rig.record().expect("kept");
    assert_eq!(kept.step, Step::GivingUp);

    // A takeover once Java answers finishes the give-up.
    rig.java.fail_mark.store(false, Ordering::Relaxed);
    rig.clock.set(1_000_000);
    let taken = record::take_over(&rig.store, BASE, "logs", "n2-b", 1_000_000, 2_000_000)
        .expect("reads")
        .expect("ran out");
    assert!(matches!(run(&ports, taken), Ended::GaveUp(_)));
    assert_eq!(rig.record(), None);
}

#[test]
fn a_takeover_copies_only_the_shards_not_yet_landed() {
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let mut held = start(&ports, "logs", WHO).expect("starts");
    Java::mark(&rig.java, Some("U:r9")).expect("marks");
    Java::block(&rig.java).expect("blocks");
    held.plan(&rig.store, BASE, [1, 3, 1], 9_000)
        .expect("plans");
    held.renew(&rig.store, BASE, (Step::Blocked, 1), 9_000)
        .expect("one landed");
    rig.clock.set(10_000);
    let taken = record::take_over(&rig.store, BASE, "logs", "n2-b", 10_000, 99_000)
        .expect("reads")
        .expect("ran out");
    assert_eq!(run(&ports, taken), Ended::Created);
    assert_eq!(rig.local.copied.borrow().as_slice(), [1]);
    // The stale runner's next write loses and changes nothing.
    assert_eq!(
        held.renew(&rig.store, BASE, (Step::Copied, 2), 9_000),
        Err(record::Lost::Moved)
    );
}

#[test]
fn a_create_whose_renewal_was_lost_is_kept_on_resume() {
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let mut held = start(&ports, "logs", WHO).expect("starts");
    Java::mark(&rig.java, Some("U:r9")).expect("marks");
    Java::block(&rig.java).expect("blocks");
    held.plan(&rig.store, BASE, [1, 3, 1], 9_000)
        .expect("plans");
    held.renew(&rig.store, BASE, (Step::Copied, 2), 9_000)
        .expect("copied");
    rig.local.holds.set(true);
    assert_eq!(run(&ports, held), Ended::Created);
    assert_eq!(rig.local.created.borrow().len(), 1, "no second create");
    assert_eq!(rig.record().map(|r| r.step), Some(Step::Created));
}

#[test]
fn a_give_up_never_reclaims_what_the_catalog_holds() {
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let mut held = start(&ports, "logs", WHO).expect("starts");
    held.give_up(&rig.store, BASE, "why", 9_000)
        .expect("gives up");
    rig.local.holds.set(true);
    let Ended::Stuck(why) = run(&ports, held) else {
        panic!("kept");
    };
    assert!(why.contains("copy is kept"), "{why}");
    assert!(rig.local.reclaimed.borrow().is_empty());
}

#[test]
fn a_runner_whose_record_moved_stops() {
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    let _taken = record::take_over(&rig.store, BASE, "logs", "n2-b", 1_000_000, 2_000_000)
        .expect("reads")
        .expect("ran out");
    assert_eq!(run(&ports, held), Ended::Lost);
    assert!(rig.local.reclaimed.borrow().is_empty());
    assert!(rig.local.copied.borrow().is_empty());
}
