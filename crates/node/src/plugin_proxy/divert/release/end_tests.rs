//! Tests of a release's last steps against a fake stock cluster and a
//! fake catalog. A test file under `#[cfg(test)]`.

use std::sync::atomic::Ordering;

use super::super::java_index::JavaIndex;
use super::super::ports::Primary;
use super::super::record::Step;
use super::fakes::{Rig, index, left_at};
use super::{Ended, run};

/// A release left created, the catalog holding its copy.
fn created(rig: &Rig) -> super::super::record::Held {
    let held = left_at(rig, Step::Created, 2);
    *rig.local.holds.borrow_mut() = Some("U".into());
    held
}

fn position(calls: &[String], prefix: &str) -> usize {
    calls
        .iter()
        .position(|c| c.starts_with(prefix))
        .unwrap_or_else(|| panic!("{prefix}: {calls:?}"))
}

#[test]
fn a_created_release_waits_fences_deletes_lifts_holds_and_unfences() {
    let rig = Rig::new();
    let held = created(&rig);
    let now = || rig.clock.get();
    let from = rig.clock.get();
    assert_eq!(run(&rig.ports(&now), held), Ended::Released(None));
    assert!(
        rig.clock.get() - from >= 290_000,
        "both waits slept on the runner's clock"
    );
    let calls = rig.java.calls();
    let fence = position(&calls, "fence oss-release-logs-r9 r9 U");
    let delete = position(&calls, "delete");
    assert!(position(&calls, "mark -") < fence);
    assert!(fence < delete);
    assert!(delete < position(&calls, "unfence oss-release-logs-r9"));
    assert!(rig.java.index.lock().expect("lock").is_none());
    assert!(rig.java.fences.lock().expect("lock").is_empty());
    assert_eq!(rig.local.asked.borrow().as_slice(), ["lift U"]);
    assert_eq!(rig.record(), None, "the record is deleted at the end");
}

#[test]
fn a_refused_fence_stops_the_release_created_and_java_keeps_its_index() {
    let rig = Rig::new();
    let held = created(&rig);
    rig.java.fail_fence.store(true, Ordering::Relaxed);
    let now = || rig.clock.get();
    let Ended::Stuck(why) = run(&rig.ports(&now), held) else {
        panic!("stuck");
    };
    assert!(why.contains("fence"), "{why}");
    assert!(!rig.java.calls().iter().any(|c| c == "delete"));
    assert!(rig.java.index.lock().expect("lock").is_some());
    let kept = rig.record().expect("kept");
    assert_eq!(kept.step, Step::Created);
    assert_eq!(kept.stuck.as_deref(), Some(why.as_str()));
    // The next run moves on and forgets why it stopped.
    rig.java.fail_fence.store(false, Ordering::Relaxed);
    let held = super::super::record::read_held(rig.store.as_ref(), "own/", "logs")
        .expect("read")
        .expect("held");
    let mut held = held;
    held.renew(rig.store.as_ref(), "own/", (Step::Deleting, 2), 9_000)
        .expect("moved");
    assert_eq!(held.record.stuck, None);
}

#[test]
fn an_index_deleted_in_java_first_removes_this_clusters_copy() {
    let rig = Rig::new();
    let held = created(&rig);
    *rig.java.index.lock().expect("lock") = None;
    let now = || rig.clock.get();
    assert_eq!(run(&rig.ports(&now), held), Ended::DeletedInJava);
    assert_eq!(rig.local.asked.borrow().as_slice(), ["remove U"]);
    assert_eq!(*rig.local.holds.borrow(), None);
    assert!(
        rig.java
            .calls()
            .iter()
            .any(|c| c == "unfence oss-release-logs-r9")
    );
    assert_eq!(rig.record(), None);

    // Another index of the name in Java is not the released one either.
    let rig = Rig::new();
    let held = created(&rig);
    if let Some(java) = rig.java.index.lock().expect("lock").as_mut() {
        java.uuid = "N".into();
    }
    let now = || rig.clock.get();
    assert_eq!(run(&rig.ports(&now), held), Ended::DeletedInJava);
    assert!(
        rig.java.index.lock().expect("lock").is_some(),
        "left as it is"
    );
}

#[test]
fn a_mapping_change_before_the_delete_gives_the_release_up_copy_first() {
    let rig = Rig::new();
    let held = created(&rig);
    if let Some(java) = rig.java.index.lock().expect("lock").as_mut() {
        java.versions[0] = 2;
    }
    let now = || rig.clock.get();
    let Ended::GaveUp(why) = run(&rig.ports(&now), held) else {
        panic!("gives up");
    };
    assert!(why.contains("mapping or aliases"), "{why}");
    assert_eq!(rig.local.asked.borrow().as_slice(), ["remove U"]);
    assert!(!rig.java.blocked(), "Java takes writes again");
    assert!(!rig.java.calls().iter().any(|c| c == "delete"));
    assert!(rig.java.fences.lock().expect("lock").is_empty());
}

#[test]
fn a_delete_whose_answer_was_lost_is_not_sent_again() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Deleting, 2);
    *rig.local.holds.borrow_mut() = Some("U".into());
    *rig.java.index.lock().expect("lock") = None;
    let now = || rig.clock.get();
    assert_eq!(run(&rig.ports(&now), held), Ended::Released(None));
    assert!(!rig.java.calls().iter().any(|c| c == "delete"));
}

#[test]
fn a_release_deleting_or_holding_never_gives_up() {
    let rig = Rig::new();
    let mut held = left_at(&rig, Step::Holding, 2);
    assert!(
        held.give_up(rig.store.as_ref(), "own/", "why", 9_000)
            .is_err()
    );
}

/// An index of the name Java created during the hold.
fn re_created(rig: &Rig, docs: u64) {
    *rig.java.index.lock().expect("lock") = Some(JavaIndex {
        uuid: "N".into(),
        write_block: true,
        ..index()
    });
    *rig.java.primaries.lock().expect("lock") = vec![
        Primary {
            started: true,
            docs: Some(docs),
        };
        2
    ];
}

#[test]
fn an_empty_index_the_fence_made_is_deleted_and_any_other_reported() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Holding, 2);
    *rig.local.holds.borrow_mut() = Some("U".into());
    re_created(&rig, 0);
    let now = || rig.clock.get();
    assert_eq!(run(&rig.ports(&now), held), Ended::Released(None));
    assert!(rig.java.index.lock().expect("lock").is_none(), "deleted");

    let rig = Rig::new();
    let held = left_at(&rig, Step::Holding, 2);
    *rig.local.holds.borrow_mut() = Some("U".into());
    re_created(&rig, 4);
    let now = || rig.clock.get();
    let Ended::Released(Some(note)) = run(&rig.ports(&now), held) else {
        panic!("reported");
    };
    assert!(note.contains("again as [N]"), "{note}");
    assert!(rig.java.index.lock().expect("lock").is_some(), "kept");
    assert!(!rig.java.calls().iter().any(|c| c == "delete"));
}

#[test]
fn an_index_deleted_here_during_the_release_is_not_lifted_and_said() {
    let rig = Rig::new();
    let held = left_at(&rig, Step::Holding, 2);
    *rig.java.index.lock().expect("lock") = None;
    let now = || rig.clock.get();
    let Ended::Released(Some(note)) = run(&rig.ports(&now), held) else {
        panic!("said");
    };
    assert_eq!(rig.local.asked.borrow().as_slice(), ["lift U"]);
    assert!(
        note.contains("deleted from this cluster's catalog"),
        "{note}"
    );
}
