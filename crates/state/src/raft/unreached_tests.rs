//! A caller that could not reach a quiet group's leader says so to the
//! follower it reaches (ADR 0909 P5): that follower campaigns now, by
//! pre-vote, and nothing else changes.

use super::quiesce_tests::{append, follower, quiesce, sends};
use super::tests::sync_all;
use super::*;

fn quiet() -> Raft {
    let mut r = follower(Bug::None);
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, quiesce(2));
    assert!(r.quiet());
    r
}

// Ticks until `r` sends a pre-vote, within three election timeouts.
fn ticks_to_pre_vote(r: &mut Raft) -> u32 {
    let most = r.cfg.election_ticks.saturating_mul(3);
    let ticks = (0..most)
        .position(|_| {
            sends(&sync_all(r, Input::Tick))
                .iter()
                .any(|(_, m)| matches!(m, Msg::PreVote { .. }))
        })
        .expect("a pre-vote");
    u32::try_from(ticks).unwrap()
}

fn unreached(ids: &[NodeId]) -> Input {
    told(ids, 0)
}

fn told(ids: &[NodeId], place: u32) -> Input {
    Input::LeaderUnreached {
        unreached: ids.to_vec(),
        place,
    }
}

#[test]
fn a_quiet_follower_whose_leader_a_caller_could_not_reach_campaigns_at_once() {
    let mut r = quiet();
    sync_all(&mut r, unreached(&[0]));
    assert!(!r.quiet());
    // The first member told: up to a heartbeat of jitter.
    let ticks = ticks_to_pre_vote(&mut r);
    assert!(ticks <= r.cfg.heartbeat_ticks, "{ticks} ticks");
    // It still asks: a pre-vote, its term unchanged.
    assert_eq!(r.term(), 1);
}

#[test]
fn a_follower_told_second_waits_a_place_whatever_its_voter_order() {
    let mut r = quiet();
    sync_all(&mut r, told(&[0], 1));
    let hb = r.cfg.heartbeat_ticks;
    let step = hb * 4 + 3;
    let ticks = ticks_to_pre_vote(&mut r);
    assert!((step..=step + hb).contains(&ticks), "{ticks} ticks");
}

#[test]
fn a_follower_woken_by_the_call_and_hinted_after_campaigns_at_once_too() {
    let mut r = quiet();
    sync_all(
        &mut r,
        Input::Read {
            req: 1,
            query: Query::Members,
        },
    );
    sync_all(&mut r, unreached(&[0]));
    let ticks = ticks_to_pre_vote(&mut r);
    assert!(ticks <= r.cfg.heartbeat_ticks, "{ticks} ticks");
}

#[test]
fn another_member_unreached_an_awake_group_or_a_leader_heard_changes_nothing() {
    let e = |r: &Raft| r.cfg.election_ticks;
    // Another member than its leader: the woken follower waits as before.
    let mut r = quiet();
    sync_all(&mut r, unreached(&[2]));
    assert!(r.quiet());
    // An awake follower (quiescing never ran) keeps its own timeout.
    let mut awake = follower(Bug::None);
    sync_all(&mut awake, unreached(&[0]));
    assert!(awake.soon.is_none());
    let ticks = ticks_to_pre_vote(&mut awake);
    assert!(ticks + 1 >= e(&awake), "{ticks} ticks");
    // Its leader heard since the wake: the hint is too late to matter.
    let mut r = quiet();
    sync_all(
        &mut r,
        Input::Read {
            req: 1,
            query: Query::Members,
        },
    );
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, unreached(&[0]));
    assert!(r.soon.is_none());
    // A leader takes no notice.
    let mut l = follower(Bug::None);
    l.role = Role::Leader;
    sync_all(&mut l, unreached(&[0, 2]));
    assert_eq!(l.role(), Role::Leader);
}
