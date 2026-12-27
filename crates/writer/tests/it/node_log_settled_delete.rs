//! Deleting a fenced, settled epoch while a lease still names it: what a
//! crash between batches leaves is a prefix from the trim point and the
//! fence, readable by the next judgment (docs/specs/stock-log-upkeep).

use std::time::Duration;

use crate::common::{blob, count, emulated};
use oss_blob::S3Op;
use oss_blob::emulator::hold::Release;

#[test]
fn a_settled_epoch_goes_from_above_its_fence_down_and_the_fence_last() {
    let (store, log) = emulated();
    for ordinal in (0..2001).chain([2500, 3024, 3025]) {
        log.append(4, ordinal, &blob(ordinal)).expect("lands");
    }
    let here = |ordinal| log.read_entry(4, ordinal).expect("reads").is_some();
    // Above the fence (two batches), below it (two), the fence (one).
    let holds = store.hold_next(S3Op::Delete, 5);
    let deleting = {
        let log = log.clone();
        std::thread::spawn(move || log.delete_settled(4, 100, 2000))
    };
    for (i, hold) in holds.iter().enumerate() {
        assert!(hold.wait_arrived(Duration::from_secs(10)), "batch {i}");
        match i {
            2 => {
                assert!(!here(2500) && !here(3024), "above the fence first");
                assert!(here(1999) && here(2000));
            }
            3 => {
                assert!(!here(1000) && !here(1999), "the top of the range");
                assert!(
                    here(999) && here(100) && here(2000),
                    "a prefix and the fence"
                );
            }
            4 => assert!(!here(100) && here(2000), "the fence last"),
            _ => {}
        }
        hold.release(Release::Land);
    }
    deleting.join().expect("joins").expect("deletes");
    assert!(here(99) && !here(2000), "below the trim point stays");
    assert!(here(3025), "past the widest barrier stays");
    assert_eq!(count(&store, S3Op::Delete), 5);
}

#[test]
fn a_stop_between_batches_leaves_a_log_the_next_fence_and_delete_finish() {
    use oss_format::NodeLogEpoch;
    use oss_writer::log::NodeLogTakeover;
    let (store, log) = emulated();
    for ordinal in 0..1100 {
        log.append(4, ordinal, &blob(ordinal)).expect("lands");
    }
    let named = vec![NodeLogEpoch {
        epoch: 4,
        trim: 0,
        landed: 0,
    }];
    let fenced = NodeLogTakeover::new(log.clone(), named.clone(), "collector", 1);
    fenced.fence_all().expect("fences");
    let end = fenced.ends().expect("ends")[&4];
    assert_eq!(end, 1100);
    // Above the fence (two batches), the top thousand below it, then a
    // stop before the last hundred and the fence.
    let holds = store.hold_next(S3Op::Delete, 4);
    let deleting = {
        let log = log.clone();
        std::thread::spawn(move || log.delete_settled(4, 0, end))
    };
    for (i, hold) in holds.iter().enumerate() {
        assert!(hold.wait_arrived(Duration::from_secs(10)), "batch {i}");
        hold.release(if i == 3 { Release::Fail } else { Release::Land });
    }
    assert!(deleting.join().expect("joins").is_err());
    let here = |ordinal| log.read_entry(4, ordinal).expect("reads").is_some();
    assert!(
        here(99) && !here(100) && here(1100),
        "a prefix and the fence"
    );
    // The next judgment fences again, lower, and its delete reaches the
    // old fence.
    let again = NodeLogTakeover::new(log.clone(), named, "collector", 1);
    again.fence_all().expect("fences again");
    let end = again.ends().expect("ends")[&4];
    assert_eq!(end, 100);
    log.delete_settled(4, 0, end).expect("deletes");
    assert!((0..=2124).all(|ordinal| !here(ordinal)), "nothing left");
}
