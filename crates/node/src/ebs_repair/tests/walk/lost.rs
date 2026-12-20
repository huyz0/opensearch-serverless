//! What the walks tell the lease of lines on node disks
//! (docs/specs/ebs-health D1, D2).

// ARITH: test clock values are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering;

use oss_format::EbsNamed;

use super::WalkRig;
use crate::ebs_repair::walk::NO_COPY;
use crate::ebs_repair::{Copied, Repair};

/// A rig whose index `disk` is on node disks, the switch on, its shard
/// `d/0` answering `answer`.
fn rig(answer: Result<Copied, &'static str>) -> WalkRig {
    let walk = WalkRig::new(&[(1, &[("d/0", Some("disk")), ("h/0", Some("logs"))])]);
    walk.ebs.store(true, Ordering::SeqCst);
    walk.copies.disks.lock().unwrap().push("disk".to_owned());
    walk.answer(answer);
    walk
}

impl WalkRig {
    fn answer(&self, answer: Result<Copied, &'static str>) {
        self.copies
            .answers
            .lock()
            .unwrap()
            .insert("d/0".to_owned(), answer);
    }

    /// Walks again, past the longest backoff.
    fn again(&self, repair: &Repair) {
        self.rig.now.fetch_add(600_000, Ordering::SeqCst);
        self.settle(repair);
    }
}

fn d() -> Option<EbsNamed> {
    Some(EbsNamed {
        count: 1,
        uuids: vec!["d".to_owned()],
    })
}

// docs/specs/ebs-health AC-6
#[test]
fn a_line_no_holder_has_is_lost_after_two_walks_in_a_row_and_waits_before() {
    let walk = rig(Err(NO_COPY));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(repair.ebs_lines(), (None, d()), "one walk: waiting only");
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (d(), d()), "two in a row: lost");
    // A busy answer may hide a copy: not lost, and the row starts again.
    walk.answer(Err("fleet"));
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (None, d()), "busy: waiting only");
    walk.answer(Err(NO_COPY));
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (None, d()), "one in a row again");
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (d(), d()));
    // Copied once a holder has it: neither, and the entry ends.
    walk.answer(Ok(Copied::Kept));
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (None, None));
    assert_eq!(walk.pending(), 0);
}

// docs/specs/ebs-health AC-6
#[test]
fn a_lost_line_whose_index_is_gone_is_named_no_more() {
    let walk = rig(Err(NO_COPY));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    walk.again(&repair);
    assert_eq!(repair.ebs_lines().0, d());
    walk.answer(Ok(Copied::Gone));
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (None, None));
}

// docs/specs/ebs-health AC-6
#[test]
fn a_line_in_its_grace_waits_and_is_never_lost() {
    let walk = rig(Err(NO_COPY));
    walk.copies
        .graces
        .lock()
        .unwrap()
        .insert("disk".to_owned(), 3_600_000);
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (None, d()), "in grace: never asked");
}

// docs/specs/ebs-health AC-6
#[test]
fn a_node_that_no_longer_walks_the_entry_names_its_lines_no_more() {
    let walk = rig(Err(NO_COPY));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    walk.again(&repair);
    assert_eq!(repair.ebs_lines(), (d(), d()));
    // A node that wins the entry joins: it walks the lines from now on.
    let id = super::again::beats_a();
    walk.rig
        .fleet
        .live
        .lock()
        .unwrap()
        .push(crate::ebs_repair::tests::lease(
            &id,
            "e",
            crate::ebs_repair::tests::START + 100 * crate::ebs_repair::tests::GRACE,
        ));
    repair.tick();
    assert_eq!(repair.ebs_lines(), (None, None));
}
