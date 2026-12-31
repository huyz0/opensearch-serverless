use std::sync::Arc;

use oss_replication::{LeaderIndex, RemoteError};

use super::super::held::{Came, Table};
use super::super::step::{Outcome, kind};
use super::{Found, due, verdict};
use crate::writer::migrate::follow::{Follow, State, Why};

fn follow(bucket: Option<&str>) -> Follow {
    Follow {
        follower: "copy".to_owned(),
        follower_uuid: "copy-uuid".to_owned(),
        leader_alias: "east".to_owned(),
        leader_index: "logs".to_owned(),
        leader_uuid: "logs-uuid".to_owned(),
        leader_bucket: bucket.map(str::to_owned),
        shards: 1,
        state: State::Syncing,
        reason: None,
        reason_kind: None,
        epoch: 0,
        started_millis: 5,
        node: None,
        ephemeral: None,
        claimed_millis: None,
    }
}

fn leader(uuid: &str, shards: u32, bucket: Option<&str>) -> Result<LeaderIndex, RemoteError> {
    Ok(LeaderIndex {
        uuid: uuid.to_owned(),
        number_of_shards: shards,
        mapping: None,
        bucket: bucket.map(str::to_owned),
        settings: Vec::new(),
    })
}

#[test]
fn a_leader_read_tells_same_deleted_replaced_and_moved_apart() {
    let f = follow(Some("b1"));
    assert_eq!(verdict(&f, leader("logs-uuid", 1, Some("b1"))), Found::Same);
    let kind = |found: Found| match found {
        Found::Gone(why, text) => {
            assert!(text.contains("[logs]"), "{text}");
            Some(why)
        }
        _ => None,
    };
    assert_eq!(
        kind(verdict(&f, Err(RemoteError::Missing))),
        Some(Why::LeaderDeleted)
    );
    assert_eq!(
        kind(verdict(&f, leader("other-uuid", 1, Some("b1")))),
        Some(Why::LeaderReplaced)
    );
    assert_eq!(
        kind(verdict(&f, leader("logs-uuid", 2, Some("b1")))),
        Some(Why::StepFailed)
    );
    assert_eq!(
        kind(verdict(&f, Err(RemoteError::OnNodeDisks))),
        Some(Why::StepFailed)
    );
    assert_eq!(
        verdict(&f, leader("logs-uuid", 1, None)),
        Found::Moved(None)
    );
    assert_eq!(
        verdict(&follow(None), leader("logs-uuid", 1, Some("b2"))),
        Found::Moved(Some("b2".to_owned()))
    );
    assert_eq!(
        verdict(&f, Err(RemoteError::Store("down".to_owned()))),
        Found::Unread
    );
    assert_eq!(
        verdict(&f, Err(RemoteError::Format("bad".to_owned()))),
        Found::Unread
    );
}

#[test]
fn a_leader_is_checked_at_the_first_no_commit_on_not_a_member_and_after_quiet() {
    let mut table = Table::default();
    table.hold(Arc::new(follow(None)), 1, 0, 100);
    let held = table.get_mut("copy").expect("held");
    let idle = Outcome::Came(Came::Idle);
    let every = 1_000;
    // Quiet, but not for long enough.
    assert!(!due(held, &idle, 600, every));
    // The first no-commit since it was taken on, and not the second.
    assert!(due(held, &Outcome::NoCommit, 700, every));
    assert!(!due(held, &Outcome::NoCommit, 800, every));
    // A landing puts the quiet clock back.
    assert!(!due(held, &Outcome::Came(Came::Landed), 1_600, every));
    assert!(!due(held, &idle, 2_500, every));
    assert!(due(held, &idle, 2_600, every));
    assert!(!due(held, &idle, 2_700, every));
    let passing = Outcome::Passing(kind::STORE);
    assert!(due(held, &passing, 3_600, every));
    assert!(due(held, &Outcome::NoCommit, 4_600, every));
    // Not a member: always.
    let not = Outcome::NotAMember("not a member".to_owned());
    assert!(due(held, &not, 4_601, every));
    assert!(due(held, &not, 4_602, every));
    // A step that finds the leader a member again starts its tries over.
    held.not_member = 2;
    assert!(!due(held, &Outcome::Came(Came::Landed), 9_000, every));
    assert_eq!(held.not_member, 0);
    // Nothing else asks.
    assert!(!due(held, &Outcome::Ended, 9_000, every));
    assert!(!due(
        held,
        &Outcome::Copy { may_create: false },
        9_000,
        every
    ));
}

#[test]
fn a_checked_step_pauses_a_gone_leader_follows_a_moved_one_and_keeps_the_rest() {
    let gone = || Found::Gone(Why::LeaderDeleted, "deleted".to_owned());
    let not = || Outcome::NotAMember("not a member".to_owned());
    let idle = || Outcome::Came(Came::Idle);
    let after_check = |outcome, found| super::after_check(outcome, found, true);
    assert_eq!(
        after_check(idle(), gone()),
        (
            Outcome::Failed(Why::LeaderDeleted, "deleted".to_owned()),
            None
        )
    );
    assert_eq!(after_check(not(), Found::Moved(None)), (idle(), Some(None)));
    assert_eq!(
        after_check(Outcome::NoCommit, Found::Moved(Some("b".to_owned()))),
        (idle(), Some(Some("b".to_owned())))
    );
    assert_eq!(
        after_check(idle(), Found::Moved(None)),
        (idle(), Some(None))
    );
    assert_eq!(
        after_check(not(), Found::Unread),
        (Outcome::Passing(kind::REMOTE), None)
    );
    assert_eq!(
        after_check(not(), Found::Same),
        (Outcome::Passing(kind::REMOTE), None)
    );
    // Past its tries, a leader still not a member pauses the follow.
    assert_eq!(super::after_check(not(), Found::Same, false), (not(), None));
    assert_eq!(
        super::after_check(not(), Found::Unread, false),
        (not(), None)
    );
    assert_eq!(after_check(idle(), Found::Unread), (idle(), None));
    assert_eq!(
        after_check(Outcome::NoCommit, Found::Same),
        (Outcome::NoCommit, None)
    );
}
