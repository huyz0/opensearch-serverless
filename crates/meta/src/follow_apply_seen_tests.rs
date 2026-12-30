//! Steps of a follow past its first copy: what a step remembers for the
//! next, and a follower that is gone; compiled only under `#[cfg(test)]`.

use super::*;

/// One remembered step: `seen` is read and updated, `may_create` says
/// whether a missing follower manifest may be made.
fn seen_step(
    copy: &FollowCopy,
    seen: &mut Seen,
    may_create: bool,
) -> Result<Followed, RestoreError> {
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    copy.follow_shard_seen(
        (LEADER, FOLLOWER),
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        (&|| false, &|| true),
        seen,
        may_create,
    )
}

/// The requests both stores served.
fn served(leader: &Emulator, follower: &Emulator) -> u64 {
    S3Op::ALL
        .iter()
        .map(|op| {
            follower
                .meter()
                .count(*op)
                .saturating_add(leader.meter().count(*op))
        })
        .sum()
}

#[test]
fn a_remembered_step_of_an_unchanged_shard_reads_only_the_leader_commit() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let copy = copier(&leader, &follower);
    let mut seen = Seen::default();
    seen_step(&copy, &mut seen, true).unwrap();
    assert!(seen.leader.is_some() && seen.follower.is_some(), "{seen:?}");
    let before = served(&leader, &follower);
    assert_eq!(
        seen_step(&copy, &mut seen, false).unwrap(),
        Followed::Unchanged { term: 1 }
    );
    assert_eq!(
        served(&leader, &follower) - before,
        1,
        "the leader's register"
    );
    // A new leader commit is read in full and lands.
    publish(&leader, 4, &[("_0.cfs", b"compound"), ("_1.cfs", b"more")]);
    match seen_step(&copy, &mut seen, false).unwrap() {
        Followed::Landed { term, files, .. } => assert_eq!((term, files), (2, 1)),
        other => panic!("not landed: {other:?}"),
    }
    let before = served(&leader, &follower);
    assert_eq!(
        seen_step(&copy, &mut seen, false).unwrap(),
        Followed::Unchanged { term: 2 }
    );
    assert_eq!(served(&leader, &follower) - before, 1);
}

#[test]
fn a_step_that_may_not_create_leaves_a_follower_with_no_manifest_alone() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let mut seen = Seen::default();
    assert_eq!(
        seen_step(&copier(&leader, &follower), &mut seen, false).unwrap(),
        Followed::NoFollower
    );
    assert_eq!(manifest(&follower), None);
    let wrote: u64 = S3Op::ALL
        .iter()
        .filter(|op| op.price_class() != PriceClass::GetClass)
        .map(|op| follower.meter().count(*op))
        .sum();
    assert_eq!(wrote, 0, "nothing written");
    assert_eq!(seen, Seen::default());
}

#[test]
fn a_failed_step_forgets_what_it_saw() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let mut seen = Seen {
        leader: Some([9; 16]),
        follower: Some((1, 1)),
        generation: None,
    };
    let copy = copier(&leader, &follower).with_leader_bucket(Some("b1"));
    // A bucket member past shard 0 is refused: an error.
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let refused = copy.follow_shard_seen(
        (("logs", "Lu1", 1), ("logs-copy", "Fu1", 1)),
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        (&|| false, &|| true),
        &mut seen,
        false,
    );
    assert!(refused.is_err());
    assert_eq!(seen, Seen::default());
}

#[test]
fn a_step_from_no_commit_remembers_no_read_generation() {
    let (leader, follower) = stores();
    let mut seen = Seen {
        generation: Some(40),
        ..Seen::default()
    };
    assert_eq!(
        seen_step(&copier(&leader, &follower), &mut seen, false).unwrap(),
        Followed::NoCommit
    );
    assert_eq!(seen.generation, None);
    // A step from a commit remembers the generation it was read at.
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    seen_step(&copier(&leader, &follower), &mut seen, true).unwrap();
    assert!(seen.generation.is_some(), "{seen:?}");
}
