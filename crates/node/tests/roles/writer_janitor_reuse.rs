//! docs/specs/janitor-pin-reuse: the janitor keeps its pin snapshot across passes.

use super::*;

fn lists(r: &Rig) -> u64 {
    r.store.meter().count(S3Op::List)
}

/// The LISTs a second pass makes after a first, with a pin snapshot kept
/// for `reuse_millis`.
fn second_pass_lists(reuse_millis: u64) -> u64 {
    let r = rig();
    r.pass.set_pin_reuse_millis(reuse_millis);
    published_with_an_orphan(&r);
    r.pass.run(LIVE);
    let before = lists(&r);
    r.pass.run(LIVE);
    lists(&r).saturating_sub(before)
}

// AC-3 and AC-4
#[test]
fn a_kept_pin_snapshot_saves_the_pass_its_two_listings() {
    let fresh = second_pass_lists(0);
    let kept = second_pass_lists(3_600_000);
    assert_eq!(
        fresh - kept,
        2,
        "the points in time and the snapshots are listed once, not each pass"
    );
}

// AC-1: a blob first seen under a snapshot goes under a later one, not the same.
#[test]
fn a_blob_goes_under_the_next_snapshot_not_the_one_it_was_first_seen_under() {
    let r = rig();
    r.pass.set_pin_reuse_millis(100);
    let key = published_with_an_orphan(&r);
    assert_eq!(r.pass.run(LIVE).deleted, 0);
    assert_eq!(r.pass.run(LIVE).deleted, 0, "the same snapshot");
    assert!(exists(&r, &key));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.pass.run(LIVE).deleted, 1, "a fresh snapshot");
    assert!(!exists(&r, &key));
}

// AC-8
#[test]
fn lowering_the_setting_to_zero_drops_the_kept_snapshot_at_once() {
    let r = rig();
    r.pass.set_pin_reuse_millis(3_600_000);
    let key = published_with_an_orphan(&r);
    r.pass.run(LIVE);
    assert_eq!(r.pass.run(LIVE).deleted, 0, "kept");
    r.pass.set_pin_reuse_millis(0);
    assert_eq!(r.pass.run(LIVE).deleted, 1, "read afresh");
    assert!(!exists(&r, &key));
}

// AC-5: a failed read is never answered from the old snapshot.
#[test]
fn a_failed_refresh_drops_the_kept_snapshot() {
    let r = rig_in(1 << 20, BUFFER);
    r.pass.set_pin_reuse_millis(100);
    published_with_an_orphan(&r);
    r.pass.run(LIVE);
    std::thread::sleep(Duration::from_millis(150));
    // More views than the cap: the refresh fails and the pass deletes nothing.
    for n in 0..101u8 {
        let id = format!("{n:0>22}");
        let view = PointInTime {
            id,
            index: "other".to_owned(),
            index_uuid: Some("other-uuid".to_owned()),
            expires_at_millis: 9_000_000,
            capturing: false,
            shards: vec![PitShard {
                shard: 0,
                term: 1,
                files: vec![PitFile {
                    name: "x".to_owned(),
                    location: "t=1".to_owned(),
                    length: Some(1),
                }],
            }],
        };
        r.pits.create(&view, &mut vec![0u8; BUFFER]).expect("view");
    }
    let capped = r.pass.run(LIVE);
    assert!(capped.skipped.is_some(), "{capped:?}");
    assert_eq!(capped.deleted, 0);
}

// AC-7: a pin that a kept snapshot still holds does not rest the shard.
#[test]
fn a_shard_a_kept_snapshot_pins_is_judged_again_under_a_fresh_one() {
    let r = rig();
    r.pass.set_pin_reuse_millis(100);
    let key = published_with_an_orphan(&r);
    let view = PointInTime {
        id: ID.to_owned(),
        index: "logs".to_owned(),
        index_uuid: Some("logs-uuid".to_owned()),
        expires_at_millis: 9_000_000,
        capturing: false,
        shards: vec![PitShard {
            shard: 0,
            term: 1,
            files: vec![PitFile {
                name: "orphan".to_owned(),
                location: "t=1".to_owned(),
                length: Some(3),
            }],
        }],
    };
    r.pits.create(&view, &mut vec![0u8; BUFFER]).expect("view");
    r.pass.run(LIVE);
    // The view is released, and a commit makes the shard due while the
    // snapshot that holds the view is still kept.
    assert!(
        r.pits
            .release(ID, &mut vec![0u8; BUFFER])
            .expect("released")
    );
    write(&r.role);
    assert_eq!(r.role.publish_due().published, 1);
    r.pass.run(LIVE);
    assert!(exists(&r, &key), "the kept snapshot still pins it");
    // Past the window the snapshot is read again: the shard is due, sees the
    // blob, and the snapshot after that deletes it.
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(150));
        if r.pass.run(LIVE).deleted == 1 {
            break;
        }
    }
    assert!(!exists(&r, &key));
}
