//! Steps that stop before they land: a cancel, and a follow that ended
//! while the step copied; compiled only under `#[cfg(test)]`.

use super::*;

#[test]
fn a_cancel_before_a_copy_stops_the_step_with_no_manifest() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let cancelled = copier(&leader, &follower).follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| true,
        &|| true,
    );
    assert!(matches!(cancelled, Err(RestoreError::Cancelled)));
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_step_its_follow_no_longer_allows_lands_nothing_after_the_copy() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    step(&copier(&leader, &follower)).unwrap();
    let before = follower_commit(&follower);
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let asked = std::cell::Cell::new(0);
    let refused = copier(&leader, &follower).follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        &|| {
            asked.set(asked.get() + 1);
            false
        },
    );
    assert!(
        matches!(refused, Err(RestoreError::Cancelled)),
        "{refused:?}"
    );
    assert_eq!(asked.get(), 1, "asked once, before the swap");
    assert_eq!(
        follower_commit(&follower),
        before,
        "the manifest is unmoved"
    );
}

#[test]
fn a_first_manifest_its_follow_ended_during_the_create_is_taken_back() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let asked = std::cell::Cell::new(0);
    let refused = copier(&leader, &follower).follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        // Allowed before the create, ended by the time it is asked again.
        &|| {
            asked.set(asked.get() + 1);
            asked.get() == 1
        },
    );
    assert!(
        matches!(refused, Err(RestoreError::Cancelled)),
        "{refused:?}"
    );
    assert_eq!(asked.get(), 2, "asked before the create and after it");
    assert!(manifest(&follower).is_none(), "the create is taken back");
    assert!(
        step(&copier(&leader, &follower)).is_ok(),
        "a later follow creates it again"
    );
}
