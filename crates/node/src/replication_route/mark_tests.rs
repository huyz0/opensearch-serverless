use std::cell::RefCell;

use super::{AUTO_PAUSED, ends_as, mark_entry};
use crate::writer::migrate::follow::{Follow, State, Why};

fn paused(epoch: u64) -> Follow {
    Follow {
        follower: "copy".into(),
        follower_uuid: "Fu".into(),
        leader_alias: "east".into(),
        leader_index: "logs".into(),
        leader_uuid: "Lu".into(),
        leader_bucket: None,
        shards: 1,
        state: State::Paused,
        reason: None,
        reason_kind: None,
        epoch,
        started_millis: 1,
        node: None,
        ephemeral: None,
        claimed_millis: None,
    }
}

/// The marks `mark_entry` makes of `follow` while the record reads `now`.
fn marks(follow: &Follow, now: Result<Option<Follow>, String>) -> (Vec<bool>, bool) {
    let made = RefCell::new(Vec::new());
    let mark = |p| {
        made.borrow_mut().push(p);
        Ok(())
    };
    let read = || now.clone();
    let ok = mark_entry(&mark, &read, follow, true).is_ok();
    (made.into_inner(), ok)
}

#[test]
fn a_paused_mark_stands_only_over_the_same_paused_record() {
    let pause = paused(1);
    assert_eq!(marks(&pause, Ok(Some(pause.clone()))), (vec![true], true));
    // A resume moved the record on after the pause read it.
    let resumed = Follow {
        state: State::Syncing,
        epoch: 2,
        ..pause.clone()
    };
    assert_eq!(marks(&pause, Ok(Some(resumed))), (vec![true, false], true));
    // Paused again at a later epoch: a later pause's mark is its own.
    assert_eq!(
        marks(&pause, Ok(Some(paused(3)))),
        (vec![true, false], true)
    );
    // Stopped, or gone.
    let stopped = Follow {
        state: State::Stopped,
        ..pause.clone()
    };
    assert_eq!(marks(&pause, Ok(Some(stopped))), (vec![true, false], true));
    assert_eq!(marks(&pause, Ok(None)), (vec![true, false], true));
    // A record not read leaves the entry active, and says so.
    assert_eq!(
        marks(&pause, Err("store down".into())),
        (vec![true, false], false)
    );
}

#[test]
fn an_active_mark_reads_nothing_and_a_failed_mark_reads_nothing() {
    let read = || -> Result<Option<Follow>, String> { panic!("read") };
    let made = RefCell::new(Vec::new());
    let mark = |p| {
        made.borrow_mut().push(p);
        Ok(())
    };
    assert!(mark_entry(&mark, &read, &paused(1), false).is_ok());
    assert_eq!(made.into_inner(), vec![false]);
    let failing = |_| Err("down".to_owned());
    assert!(mark_entry(&failing, &read, &paused(1), true).is_err());
}

#[test]
fn only_a_follower_that_is_gone_fails_a_follow_and_a_pause_says_so() {
    let (state, text) = ends_as(Why::FollowerGone, "gone".into());
    assert_eq!((state, text.as_str()), (State::Failed, "gone"));
    for why in [Why::StepFailed, Why::FirstCopyFailed] {
        let (state, text) = ends_as(why, "not a member".into());
        assert_eq!(state, State::Paused);
        assert_eq!(text, format!("{AUTO_PAUSED}not a member"));
    }
}
