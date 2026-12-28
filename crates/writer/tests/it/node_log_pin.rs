//! docs/specs/unit-split-mover AC-1: a pin keeps a shard's records readable
//! in the log past its publishes, for a split to read, and lapses on its
//! own (the shell's `NodeLogPins`).

use std::time::Duration;

use crate::common::committer::{rec, rig, shard, window};
use oss_format::{NodeLogEpoch, OrdinalRange};
use oss_writer::log::PinLapsed;

const LONG: Duration = Duration::from_secs(600);

#[test]
fn a_pinned_shard_keeps_its_published_runs_readable_and_unpinning_lets_them_go() {
    let r = rig(window(0));
    r.committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands");
    let pin = r.committer.pin(&shard(1), LONG, 100).expect("pinned");
    assert!(
        r.committer.pin(&shard(1), LONG, 100).is_none(),
        "one pin a shard"
    );
    let b = r
        .committer
        .commit(&shard(1), 1, &[rec("b", 2)])
        .expect("lands")
        .expect("some");
    let c = r
        .committer
        .commit(&shard(2), 1, &[rec("c", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), b);
    r.committer.on_published(&shard(2), c);
    assert!(r.committer.unpublished_runs(&shard(1)).is_empty());
    assert!(r.committer.unpublished_runs(&shard(2)).is_empty());
    assert_eq!(
        r.committer.held_runs(&shard(1)),
        Ok([(7, vec![OrdinalRange { from: 0, to: 1 }])].into()),
        "what was unpublished at the pin, and since"
    );
    assert_eq!(
        r.committer.held_runs(&shard(2)),
        Ok([].into()),
        "an unpinned shard holds nothing once published"
    );
    assert_eq!(
        r.committer.trim_point(),
        Some(0),
        "the retained runs hold it"
    );
    r.committer.unpin(&shard(1), pin);
    assert_eq!(r.committer.held_runs(&shard(1)), Ok([].into()));
    assert_eq!(r.committer.trim_point(), Some(3));
    assert_eq!(
        r.committer.positions(),
        [NodeLogEpoch {
            epoch: 7,
            trim: 3,
            landed: 3
        }]
    );
}

#[test]
fn held_runs_list_what_a_pin_kept_then_what_is_unpublished() {
    let r = rig(window(0));
    let _pin = r.committer.pin(&shard(1), LONG, 100).expect("pinned");
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    r.committer
        .commit(&shard(1), 1, &[rec("b", 2)])
        .expect("lands");
    assert_eq!(
        r.committer.held_runs(&shard(1)),
        Ok([(
            7,
            vec![
                OrdinalRange { from: 0, to: 0 },
                OrdinalRange { from: 1, to: 1 }
            ]
        )]
        .into())
    );
    assert_eq!(
        r.committer.unpublished_runs(&shard(1)),
        [(7, vec![OrdinalRange { from: 1, to: 1 }])].into()
    );
}

#[test]
fn a_pin_lapses_after_its_time_and_reading_it_fails_until_it_is_unpinned() {
    let r = rig(window(0));
    let pin = r
        .committer
        .pin(&shard(1), Duration::ZERO, 100)
        .expect("pinned");
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    assert_eq!(
        r.committer.held_runs(&shard(1)),
        Err(PinLapsed::Time(Duration::ZERO)),
        "the lapse names its time"
    );
    assert_eq!(r.committer.trim_point(), Some(1), "nothing retained");
    r.committer.unpin(&shard(1), pin);
    assert_eq!(r.committer.held_runs(&shard(1)), Ok([].into()));
}

#[test]
fn a_pin_lapses_once_the_log_writes_past_its_blob_bound() {
    let r = rig(window(0));
    let _pin = r.committer.pin(&shard(1), LONG, 2).expect("pinned");
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    r.committer
        .commit(&shard(2), 1, &[rec("x", 1)])
        .expect("lands");
    assert!(
        r.committer.held_runs(&shard(1)).is_ok(),
        "two blobs: within it"
    );
    r.committer
        .commit(&shard(2), 1, &[rec("y", 2)])
        .expect("lands");
    r.committer.expire_pins();
    assert_eq!(
        r.committer.held_runs(&shard(1)),
        Err(PinLapsed::Blobs(2)),
        "the lapse names its blob bound"
    );
    assert!(
        r.committer.pin(&shard(1), LONG, 2).is_some(),
        "a new pin starts its own reckoning"
    );
    assert_eq!(r.committer.held_runs(&shard(1)), Ok([].into()));
}

#[test]
fn an_ended_epoch_holding_retained_runs_is_not_deleted_until_the_unpin() {
    let r = rig(window(0));
    let pin = r.committer.pin(&shard(1), LONG, 100).expect("pinned");
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    // A fence ends epoch 7; the next commit opens epoch 8.
    assert_eq!(r.log.fence(7, 0, "node-2", 1), Ok(1));
    assert!(r.committer.commit(&shard(2), 1, &[rec("b", 1)]).is_err());
    assert!(
        r.committer.take_complete().is_empty(),
        "epoch 7 holds shard 1's retained slot 0"
    );
    r.committer.unpin(&shard(1), pin);
    assert_eq!(
        r.committer.take_complete(),
        [NodeLogEpoch {
            epoch: 7,
            trim: 1,
            landed: 1
        }]
    );
}

#[test]
fn letting_go_of_a_lapsed_pin_leaves_a_later_pin_of_the_shard_as_it_is() {
    let r = rig(window(0));
    let stale = r
        .committer
        .pin(&shard(1), Duration::ZERO, 100)
        .expect("pinned");
    r.committer.expire_pins();
    let later = r.committer.pin(&shard(1), LONG, 100).expect("pinned again");
    assert_ne!(stale, later);
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    r.committer.unpin(&shard(1), stale);
    assert_eq!(
        r.committer.held_runs(&shard(1)),
        Ok([(7, vec![OrdinalRange { from: 0, to: 0 }])].into()),
        "the later pin still keeps its runs"
    );
    r.committer.unpin(&shard(1), later);
    assert_eq!(r.committer.held_runs(&shard(1)), Ok([].into()));
}

#[test]
fn a_pin_whose_time_passes_the_clock_never_lapses() {
    let r = rig(window(0));
    let _pin = r
        .committer
        .pin(&shard(1), Duration::MAX, 100)
        .expect("pinned");
    r.committer.expire_pins();
    assert!(
        r.committer.pin(&shard(1), LONG, 100).is_none(),
        "still pinned"
    );
}
