//! Tests of the release runner against a fake stock cluster and a fake
//! catalog. A test file under `#[cfg(test)]`.

use std::cell::Cell;
use std::sync::atomic::Ordering;

use oss_blob::{BlobStore, S3Op};

use super::super::java_index::JavaIndex;
use super::super::ports::Waits;
use super::super::record::{self, Step};
use super::fakes::{BASE, Rig};
use super::{Ended, Java, run, start};

const WHO: (&str, &str, &str) = ("n1-a", "r9", "stock/");

fn now_of(rig: &Rig) -> impl Fn() -> u64 + '_ {
    || rig.clock.get()
}

use super::fakes::left_at;

/// No wait before the delete or after it.
fn no_waits(rig: &Rig) {
    rig.waits.set(Waits {
        before_delete: 0,
        fence_hold: 0,
    });
}

#[test]
fn a_release_marks_blocks_copies_creates_and_clears_the_mark() {
    let rig = Rig::new();
    no_waits(&rig);
    // Stopped at the fence, so the release stays created.
    rig.java.fail_fence.store(true, Ordering::Relaxed);
    let now = now_of(&rig);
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
    let before = rig.store.meter().total();
    let puts = rig.store.meter().count(S3Op::Put);
    let Ended::Stuck(why) = run(&ports, held) else {
        panic!("stopped at the fence");
    };
    assert!(why.contains("fence"), "{why}");
    // A renewal before marking and blocking, marked, planned, blocked, one
    // a shard, copied, created, a renewal before the fence, then why it
    // stopped: one PUT each. The fake copy's own two reads of the record
    // are the only other requests.
    assert_eq!(rig.store.meter().count(S3Op::Put) - puts, 11);
    assert_eq!(rig.store.meter().total() - before, 13);
    assert_eq!(rig.store.meter().count(S3Op::List), 0);
    assert_eq!(
        rig.local.copied.borrow().as_slice(),
        [(0, 0), (1, 1)],
        "the record names the shards landed before each copy"
    );
    assert_eq!(rig.local.cancelled.borrow().as_slice(), [false, false]);
    assert_eq!(
        rig.local.created.borrow().as_slice(),
        [("logs".into(), true), ("logs".into(), false)]
    );
    assert_eq!(rig.java.marked(), None, "the mark is cleared");
    assert!(
        rig.java.blocked(),
        "Java's index stays blocked for the delete"
    );
    let calls = rig.java.calls();
    let at = |call: &str| calls.iter().position(|c| c == call).expect(call);
    assert!(at("mark U:r9") < at("block"));
    assert!(at("block") < at("mark -"));
    assert!(!calls.iter().any(|c| c == "unblock"));
    assert!(rig.local.reclaimed.borrow().is_empty());
    let kept = rig.record().expect("kept for the Java delete");
    assert_eq!((kept.step, kept.landed), (Step::Created, 2));
    assert_eq!(kept.stuck.as_deref(), Some(why.as_str()), "why is kept");
    assert_eq!(kept.versions, Some([1, 3, 1]), "planned once blocked");
    assert_eq!(kept.expires_millis, 61_000, "each renewal claims a minute");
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
    *rig.local.holds.borrow_mut() = Some("other".into());
    *rig.local.refuse_dry.borrow_mut() = Some("never asked".into());
    let now = now_of(&rig);
    let why = start(&rig.ports(&now), "logs", WHO).expect_err("refused");
    for part in [
        "has aliases",
        "security plugin",
        "primary not started",
        "already in this cluster's catalog",
    ] {
        assert!(why.contains(part), "{part} in {why}");
    }
    assert!(
        !why.contains("never asked"),
        "no dry create of a refused plan"
    );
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
    assert_eq!(rig.local.reclaimed.borrow().as_slice(), [0, 1]);
    assert_eq!(rig.java.marked(), None);
    assert!(!rig.java.blocked(), "the give-up lifts the release's block");
    assert_eq!(rig.record(), None, "the record is deleted");
    assert_eq!(rig.local.created.borrow().len(), 1, "only the dry create");

    // An empty shard never published lands nothing and passes.
    let rig = Rig::new();
    rig.local.unpublished.borrow_mut().push(1);
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    assert_eq!(run(&ports, held), Ended::Released(None));

    // One whose count Java does not know, or not started, waits.
    for (started, docs) in [(true, None), (false, Some(0))] {
        let rig = Rig::new();
        rig.local.unpublished.borrow_mut().push(1);
        let held = left_at(&rig, Step::Blocked, 0);
        {
            let mut primaries = rig.java.primaries.lock().expect("lock");
            primaries[1].started = started;
            primaries[1].docs = docs;
        }
        let now = now_of(&rig);
        let Ended::Stuck(why) = run(&rig.ports(&now), held) else {
            panic!("waits");
        };
        assert!(why.contains("does not count"), "{why}");
        assert_eq!(rig.record().map(|r| r.landed), Some(1));
    }

    // Java listing fewer primaries than shards waits too.
    let rig = Rig::new();
    let held = left_at(&rig, Step::Blocked, 0);
    rig.java.primaries.lock().expect("lock").pop();
    let now = now_of(&rig);
    let Ended::Stuck(why) = run(&rig.ports(&now), held) else {
        panic!("waits");
    };
    assert!(why.contains("lists 1 primaries"), "{why}");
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
    assert!(
        rig.java.blocked() && rig.java.marked().is_some(),
        "another uuid's index is not touched"
    );
    assert_eq!(
        rig.local.reclaimed.borrow().as_slice(),
        [0],
        "the shard being copied"
    );

    // A mapping change after the copy: the versions no longer match.
    let rig = Rig::new();
    let held = left_at(&rig, Step::Copied, 2);
    if let Some(index) = rig.java.index.lock().expect("lock").as_mut() {
        index.versions[0] = 2;
    }
    let now = now_of(&rig);
    let Ended::GaveUp(why) = run(&rig.ports(&now), held) else {
        panic!("gives up");
    };
    assert!(why.contains("changed its mapping"), "{why}");
    assert_eq!(rig.local.created.borrow().len(), 1, "only the dry create");
    assert_eq!(rig.local.reclaimed.borrow().as_slice(), [0, 1]);
    assert!(!rig.java.blocked());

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
fn a_resume_after_the_block_landed_blocks_again() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Marked, 0);
    Java::block(&rig.java).expect("blocked before the renewal was lost");
    let now = now_of(&rig);
    assert_eq!(run(&rig.ports(&now), held), Ended::Released(None));
    let calls = rig.java.calls();
    let unblock = calls.iter().position(|c| c == "unblock").expect("lifted");
    let block = calls.iter().rposition(|c| c == "block").expect("blocked");
    assert!(unblock < block, "{calls:?}");
}

#[test]
fn a_mark_java_does_not_acknowledge_keeps_the_record_to_retry() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Blocked, 0);
    rig.local.unpublished.borrow_mut().push(0);
    rig.java.fail_mark.store(true, Ordering::Relaxed);
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let Ended::Stuck(why) = run(&ports, held) else {
        panic!("cannot clear the mark");
    };
    assert!(why.contains("clearing the mark failed"), "{why}");
    assert_eq!(rig.record().map(|r| r.step), Some(Step::GivingUp));
    assert!(
        rig.local.reclaimed.borrow().is_empty(),
        "nothing reclaimed first"
    );

    // A takeover once Java answers finishes the give-up.
    rig.java.fail_mark.store(false, Ordering::Relaxed);
    rig.clock.set(1_000_000);
    let taken = record::take_over(
        rig.store.as_ref(),
        BASE,
        "logs",
        "n2-b",
        1_000_000,
        2_000_000,
    )
    .expect("reads")
    .expect("ran out");
    assert!(matches!(run(&ports, taken), Ended::GaveUp(_)));
    assert_eq!(rig.record(), None);
    assert_eq!(rig.java.marked(), None);
}

#[test]
fn a_takeover_copies_only_the_shards_not_yet_landed() {
    let rig = Rig::new();
    let mut held = left_at(&rig, Step::Blocked, 1);
    rig.clock.set(10_000);
    let taken = record::take_over(rig.store.as_ref(), BASE, "logs", "n2-b", 10_000, 99_000)
        .expect("reads")
        .expect("ran out");
    let now = now_of(&rig);
    assert_eq!(run(&rig.ports(&now), taken), Ended::Released(None));
    assert_eq!(rig.local.copied.borrow().as_slice(), [(1, 1)]);
    // The stale runner's next write loses and changes nothing.
    assert_eq!(
        held.renew(rig.store.as_ref(), BASE, (Step::Copied, 2), 9_000),
        Err(record::Lost::Moved)
    );
}

#[test]
fn a_copy_is_cancelled_once_its_claim_ran_out() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Blocked, 0);
    let now = || 1_000_000;
    let ports = super::Ports {
        claim_millis: 0,
        ..rig.ports(&now)
    };
    assert_eq!(run(&ports, held), Ended::Released(None));
    assert_eq!(rig.local.cancelled.borrow().as_slice(), [true, true]);
}

#[test]
fn a_copy_longer_than_half_a_claim_renews_it_and_lands() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Blocked, 0);
    // Each look at the clock is 40 s on: by each file, less than half of
    // the claim made before the shard is left.
    let clock = Cell::new(1_000_u64);
    let now = || {
        clock.set(clock.get() + 40_000);
        clock.get()
    };
    no_waits(&rig);
    let ports = rig.ports(&now);
    let puts = rig.store.meter().count(S3Op::Put);
    assert_eq!(run(&ports, held), Ended::Released(None));
    assert_eq!(rig.local.cancelled.borrow().as_slice(), [false, false]);
    // A renewal before each shard, one more during each, copied, created,
    // then a renewal before the fence, deleting, renewed before the
    // delete, holding, renewed, unfencing, renewed.
    assert_eq!(rig.store.meter().count(S3Op::Put) - puts, 13);
}

#[test]
fn a_create_whose_renewal_was_lost_is_kept_on_resume() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Copied, 2);
    *rig.local.holds.borrow_mut() = Some("U".into());
    // A settings change in Java after the create does not undo it.
    if let Some(index) = rig.java.index.lock().expect("lock").as_mut() {
        index.versions[1] = 9;
    }
    let now = now_of(&rig);
    assert_eq!(run(&rig.ports(&now), held), Ended::Released(None));
    assert_eq!(rig.local.created.borrow().len(), 1, "no second create");
    assert_eq!(rig.record(), None, "released");

    // Another uuid under the name is not this release's.
    let rig = Rig::new();
    let held = left_at(&rig, Step::Copied, 2);
    *rig.local.holds.borrow_mut() = Some("W".into());
    let now = now_of(&rig);
    let Ended::GaveUp(why) = run(&rig.ports(&now), held) else {
        panic!("gives up");
    };
    assert!(why.contains("is [W]"), "{why}");
    assert_eq!(
        rig.local.reclaimed.borrow().as_slice(),
        [0, 1],
        "its own uuid's"
    );
}

#[test]
fn a_give_up_never_reclaims_what_the_catalog_holds_once_java_holds_none() {
    let rig = Rig::new();
    let mut held = left_at(&rig, Step::Copied, 2);
    held.give_up(rig.store.as_ref(), BASE, "why", 9_000)
        .expect("gives up");
    *rig.local.holds.borrow_mut() = Some("U".into());
    *rig.java.index.lock().expect("lock") = None;
    let now = now_of(&rig);
    let Ended::Stuck(why) = run(&rig.ports(&now), held) else {
        panic!("kept");
    };
    assert!(why.contains("copy is kept"), "{why}");
    assert!(rig.local.reclaimed.borrow().is_empty());
    assert!(rig.local.asked.borrow().is_empty(), "nothing removed");
}

#[test]
fn a_give_up_after_the_create_deletes_this_clusters_copy_before_unblocking_java() {
    let rig = Rig::new();
    let mut held = left_at(&rig, Step::Created, 2);
    held.give_up(rig.store.as_ref(), BASE, "why", 9_000)
        .expect("gives up");
    *rig.local.holds.borrow_mut() = Some("U".into());
    let now = now_of(&rig);
    assert_eq!(run(&rig.ports(&now), held), Ended::GaveUp("why".into()));
    assert_eq!(rig.local.asked.borrow().as_slice(), ["remove U"]);
    assert_eq!(*rig.local.holds.borrow(), None);
    let calls = rig.java.calls();
    assert!(
        calls.iter().any(|c| c == "unblock") && calls.iter().any(|c| c == "mark -"),
        "Java is unblocked and unmarked, failing a late create's check: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("unfence oss-release-logs-r9"))
    );
    assert!(!rig.java.blocked());
    assert_eq!(rig.record(), None);
}

#[test]
fn shards_an_earlier_release_left_are_reclaimed_before_the_mark() {
    let rig = Rig::new();
    rig.local.manifests.borrow_mut().push(1);
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    assert_eq!(run(&ports, held), Ended::Released(None));
    assert_eq!(rig.local.reclaimed.borrow().as_slice(), [0, 1]);
    assert_eq!(rig.local.copied.borrow().len(), 2, "then copied afresh");
}

#[test]
fn a_runner_whose_record_moved_stops_before_changing_java() {
    let rig = Rig::new();
    let now = now_of(&rig);
    let ports = rig.ports(&now);
    let held = start(&ports, "logs", WHO).expect("starts");
    let _taken = record::take_over(
        rig.store.as_ref(),
        BASE,
        "logs",
        "n2-b",
        1_000_000,
        2_000_000,
    )
    .expect("reads")
    .expect("ran out");
    assert_eq!(run(&ports, held), Ended::Lost);
    assert!(rig.local.reclaimed.borrow().is_empty());
    assert!(rig.local.copied.borrow().is_empty());
    assert_eq!(rig.java.marked(), None, "no mark set by a runner that lost");
}
