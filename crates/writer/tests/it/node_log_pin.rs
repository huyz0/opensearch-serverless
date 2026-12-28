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

/// docs/specs/index-migration AC-7: a holder that read the shard's records
/// advances its pin past them across an epoch roll; exactly the runs at or
/// below the position go, later and unpublished ones stay, and the ended
/// epoch is then complete.
#[test]
fn an_advance_lets_go_of_exactly_what_was_read_across_an_epoch_roll() {
    let r = rig(window(0));
    let pin = r.committer.pin(&shard(1), LONG, 100).expect("pinned");
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    // A fence ends epoch 7; the next commits land in epoch 8.
    assert_eq!(r.log.fence(7, 0, "node-2", 1), Ok(1));
    assert!(r.committer.commit(&shard(2), 1, &[rec("x", 1)]).is_err());
    let b = r
        .committer
        .commit(&shard(1), 1, &[rec("b", 2)])
        .expect("lands")
        .expect("some");
    let c = r
        .committer
        .commit(&shard(1), 1, &[rec("c", 3)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), b);
    r.committer
        .commit(&shard(1), 1, &[rec("d", 4)])
        .expect("lands");
    assert_eq!((b.epoch, c.epoch), (8, 8));
    let all = r.committer.pinned_runs(&shard(1), pin).expect("held");
    assert_eq!(all.len(), 2, "{all:?}");
    // Read through b: epoch 7 whole and b go; c and d, unpublished, stay.
    r.committer
        .advance_pin(&shard(1), pin, Some(b))
        .expect("advanced");
    assert_eq!(
        r.committer.pinned_runs(&shard(1), pin),
        Ok([(
            8,
            vec![OrdinalRange {
                from: c.ordinal,
                to: c.ordinal + 1
            }]
        )]
        .into())
    );
    assert_eq!(
        r.committer
            .take_complete()
            .iter()
            .map(|e| e.epoch)
            .collect::<Vec<_>>(),
        [7],
        "nothing read holds epoch 7 back"
    );
    // Read through c while c is still unpublished: its publish keeps none
    // of it, as nobody reads it again; d stays.
    r.committer
        .advance_pin(&shard(1), pin, Some(c))
        .expect("advanced");
    r.committer.on_published(&shard(1), c);
    assert_eq!(
        r.committer.pinned_runs(&shard(1), pin),
        Ok([(
            8,
            vec![OrdinalRange {
                from: c.ordinal + 1,
                to: c.ordinal + 1
            }]
        )]
        .into()),
        "what was read is not kept again by its publish"
    );
}

/// docs/specs/index-migration AC-7: an advance restarts the bounds, so they
/// bound the gap between two reads; it never revives a lapsed pin, and a
/// holder whose pin was taken again by another reads and advances nothing.
#[test]
fn an_advance_restarts_the_bounds_but_never_revives_or_takes_another_pin() {
    let r = rig(window(0));
    let pin = r.committer.pin(&shard(1), LONG, 2).expect("pinned");
    for n in 0..2 {
        r.committer
            .commit(&shard(2), 1, &[rec(&format!("x{n}"), n + 1)])
            .expect("lands");
    }
    r.committer
        .advance_pin(&shard(1), pin, None)
        .expect("advanced");
    for n in 2..4 {
        r.committer
            .commit(&shard(2), 1, &[rec(&format!("x{n}"), n + 1)])
            .expect("lands");
    }
    assert!(
        r.committer.pinned_runs(&shard(1), pin).is_ok(),
        "four blobs since the pin, two since the advance"
    );
    r.committer
        .commit(&shard(2), 1, &[rec("x4", 5)])
        .expect("lands");
    assert_eq!(
        r.committer.advance_pin(&shard(1), pin, None),
        Err(PinLapsed::Blobs(2)),
        "a lapsed pin stays lapsed"
    );
    assert_eq!(
        r.committer.pinned_runs(&shard(1), pin),
        Err(PinLapsed::Blobs(2))
    );
    let other = r.committer.pin(&shard(1), LONG, 100).expect("pinned again");
    let a = r
        .committer
        .commit(&shard(1), 1, &[rec("a", 1)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), a);
    assert_eq!(
        r.committer.pinned_runs(&shard(1), pin),
        Err(PinLapsed::Replaced),
        "the other holder's runs are not this one's"
    );
    assert_eq!(
        r.committer.advance_pin(&shard(1), pin, Some(a)),
        Err(PinLapsed::Replaced)
    );
    assert_eq!(
        r.committer.pinned_runs(&shard(1), other),
        Ok([(
            a.epoch,
            vec![OrdinalRange {
                from: a.ordinal,
                to: a.ordinal
            }]
        )]
        .into()),
        "the stale advance let go of nothing of the other pin"
    );
    r.committer.unpin(&shard(1), other);
    assert_eq!(
        r.committer.pinned_runs(&shard(1), other),
        Err(PinLapsed::Replaced),
        "a pin let go of reads nothing"
    );
}

/// An advance restarts the time bound too: past the time since the pin but
/// not since the advance, the pin holds.
#[test]
fn an_advance_restarts_the_time_bound() {
    let r = rig(window(0));
    let ttl = Duration::from_secs(1);
    let pin = r.committer.pin(&shard(1), ttl, 100).expect("pinned");
    std::thread::sleep(Duration::from_millis(600));
    r.committer
        .advance_pin(&shard(1), pin, None)
        .expect("advanced");
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        r.committer.pinned_runs(&shard(1), pin).is_ok(),
        "1.2 s since the pin, 0.6 s since the advance"
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        r.committer.pinned_runs(&shard(1), pin),
        Err(PinLapsed::Time(ttl))
    );
}
