//! Going quiet, fed by hand (ADR 0909 P5): a follower sleeps only when it
//! holds what the leader committed, wakes for a pre-vote with its lease let
//! go, and a leader sleeps only when every peer that answered its probe
//! holds its log.

use super::tests::sync_all;
use super::*;

fn cfg(bug: Bug) -> Config {
    Config {
        quiesce_ticks: 4,
        bug,
        ..Config::default()
    }
}

pub(super) fn append(prev: u64, entries: Vec<Entry>, commit: u64) -> Input {
    Input::Recv {
        from: 0,
        msg: Msg::Append {
            term: 1,
            prev_index: prev,
            prev_term: u64::from(prev > 0),
            entries,
            commit,
            ctx: 0,
        },
    }
}

pub(super) fn quiesce(index: u64) -> Input {
    Input::Recv {
        from: 0,
        msg: Msg::Quiesce { term: 1, index },
    }
}

pub(super) fn follower(bug: Bug) -> Raft {
    let mut r = Raft::new(1, vec![0, 1, 2], cfg(bug), HardState::default(), Vec::new());
    let entries = (1..=2)
        .map(|index| Entry {
            term: 1,
            index,
            op: Op::Noop,
        })
        .collect();
    sync_all(&mut r, append(0, entries, 1));
    r
}

pub(super) fn sends(actions: &[Action]) -> Vec<(NodeId, Msg)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Send { to, msg } => Some((*to, msg.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_follower_behind_the_commit_stays_awake_until_it_holds_it() {
    let mut r = follower(Bug::None);
    sync_all(&mut r, quiesce(2));
    assert!(!r.quiet(), "commit 1 of 2: stays awake");
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, quiesce(2));
    assert!(r.quiet());
    for _ in 0..200 {
        assert!(sends(&sync_all(&mut r, Input::Tick)).is_empty(), "asleep");
    }
}

#[test]
fn a_follower_that_sleeps_behind_is_caught() {
    let mut r = follower(Bug::QuiesceUnchecked);
    sync_all(&mut r, quiesce(2));
    assert!(
        r.quiet() && r.commit_index() < 2,
        "the planted fault sleeps behind"
    );
}

#[test]
fn a_quiet_follower_woken_by_a_pre_vote_grants_one_once_two_heartbeats_pass_unheard() {
    let prevote = || Input::Recv {
        from: 2,
        msg: Msg::PreVote {
            term: 2,
            last_index: 2,
            last_term: 1,
        },
    };
    let granted = |out: &[Action]| {
        sends(out)
            .iter()
            .any(|(_, m)| matches!(m, Msg::PreVoteReply { granted: true, .. }))
    };
    for (bug, grants) in [(Bug::None, true), (Bug::NoWakeOnVote, false)] {
        let mut r = follower(bug);
        sync_all(&mut r, append(2, Vec::new(), 2));
        sync_all(&mut r, quiesce(2));
        // The first campaign finds the lease still running: a live leader
        // woken by it has two heartbeats to be heard.
        assert!(!granted(&sync_all(&mut r, prevote())), "{bug:?}");
        let hb = Config::default().heartbeat_ticks;
        for _ in 0..hb.saturating_mul(2) {
            sync_all(&mut r, Input::Tick);
        }
        assert_eq!(granted(&sync_all(&mut r, prevote())), grants, "{bug:?}");
    }
}

#[test]
fn a_heartbeat_after_a_vote_wake_keeps_the_leader() {
    let mut r = follower(Bug::None);
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, quiesce(2));
    let prevote = Input::Recv {
        from: 2,
        msg: Msg::PreVote {
            term: 2,
            last_index: 2,
            last_term: 1,
        },
    };
    sync_all(&mut r, prevote);
    sync_all(&mut r, Input::Tick);
    sync_all(&mut r, append(2, Vec::new(), 2));
    for _ in 0..4 {
        sync_all(&mut r, Input::Tick);
    }
    let out = sync_all(
        &mut r,
        Input::Recv {
            from: 2,
            msg: Msg::PreVote {
                term: 2,
                last_index: 2,
                last_term: 1,
            },
        },
    );
    assert!(
        sends(&out).is_empty(),
        "the leader was heard: the campaign is ignored"
    );
}

#[test]
fn a_call_wakes_a_quiet_follower_with_two_heartbeats_of_lease_left() {
    let woken = || {
        let mut r = follower(Bug::None);
        sync_all(&mut r, append(2, Vec::new(), 2));
        sync_all(&mut r, quiesce(2));
        let out = sync_all(
            &mut r,
            Input::Read {
                req: 1,
                query: Query::Members,
            },
        );
        assert_eq!(
            super::tests::reply(&out, 1),
            Some(Reply::NotLeader(Some(0)))
        );
        assert!(!r.quiet());
        r
    };
    // Its leader may be dead with its lease still live: it campaigns within
    // an election timeout and two heartbeats, not a randomised timeout.
    let mut r = woken();
    let (e, hb) = (r.cfg.election_ticks, r.cfg.heartbeat_ticks);
    let most = r
        .timeout
        .saturating_sub(e)
        .saturating_add(hb.saturating_mul(2));
    let ticks = (0..e.saturating_mul(3))
        .position(|_| {
            sends(&sync_all(&mut r, Input::Tick))
                .iter()
                .any(|(_, m)| matches!(m, Msg::PreVote { .. }))
        })
        .expect("a woken follower that hears no leader campaigns");
    // `ticks` counts from 0: the campaign is on tick `ticks + 1`.
    assert!(
        u32::try_from(ticks).unwrap() < most,
        "{ticks} ticks, at most {most}"
    );
    // Yet its lease runs for two heartbeats: another member's campaign
    // right after the call is refused, so a live leader is not deposed.
    let mut r = woken();
    let prevote = Input::Recv {
        from: 2,
        msg: Msg::PreVote {
            term: 2,
            last_index: 2,
            last_term: 1,
        },
    };
    let granted = sends(&sync_all(&mut r, prevote))
        .iter()
        .any(|(_, m)| matches!(m, Msg::PreVoteReply { granted: true, .. }));
    assert!(!granted, "a campaign inside the lease");
}

// Replica 0 of three, elected with 1's vote, its first entry acknowledged
// by 1 only; 2 has answered nothing.
pub(super) fn leader(bug: Bug) -> Raft {
    leader_with(cfg(bug))
}

// As [`leader`], on `cfg`.
pub(super) fn leader_with(cfg: Config) -> Raft {
    let mut r = Raft::new(0, vec![0, 1, 2], cfg, HardState::default(), Vec::new());
    let mut term = 0;
    for _ in 0..100 {
        for (_, m) in sends(&sync_all(&mut r, Input::Tick)) {
            if let Msg::PreVote { term: t, .. } = m {
                term = t;
            }
        }
        if term != 0 {
            break;
        }
    }
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::PreVoteReply {
                term,
                granted: true,
            },
        },
    );
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::VoteReply {
                term,
                granted: true,
            },
        },
    );
    assert_eq!(r.role(), Role::Leader);
    sync_all(&mut r, ack(1, 1, true, 0));
    assert_eq!(r.commit_index(), 1);
    r
}

pub(super) fn ack(from: NodeId, index: u64, success: bool, ctx: u64) -> Input {
    Input::Recv {
        from,
        msg: Msg::AppendReply {
            term: 1,
            success,
            index,
            ctx,
        },
    }
}

// Ticks the leader, answering every probe for `answer` as given; returns
// whom it told to go quiet, if it went quiet.
fn run_leader(r: &mut Raft, answer: &[(NodeId, u64, bool)]) -> Option<Vec<NodeId>> {
    for _ in 0..40 {
        let out = sends(&sync_all(r, Input::Tick));
        let told: Vec<NodeId> = out
            .iter()
            .filter(|(_, m)| matches!(m, Msg::Quiesce { .. }))
            .map(|(to, _)| *to)
            .collect();
        if r.quiet() {
            return Some(told);
        }
        for (to, m) in out {
            if let Msg::Append { ctx, .. } = m
                && let Some((_, index, ok)) = answer.iter().find(|(p, _, _)| *p == to)
            {
                sync_all(r, ack(to, *index, *ok, ctx));
            }
        }
    }
    None
}

#[test]
fn a_leader_sleeps_once_its_answering_peers_hold_the_log_and_leaves_the_silent_out() {
    let mut r = leader(Bug::None);
    let told = run_leader(&mut r, &[(1, 1, true)]);
    assert_eq!(told, Some(vec![1]), "2 never answered: it is not told");
    for _ in 0..100 {
        assert!(sends(&sync_all(&mut r, Input::Tick)).is_empty());
    }
    // A call wakes it: it heartbeats every peer at once.
    let out = sends(&sync_all(
        &mut r,
        Input::Read {
            req: 1,
            query: Query::Members,
        },
    ));
    assert!(!r.quiet());
    assert_eq!(out.len(), 2, "{out:?}");
}

#[test]
fn a_leader_with_a_peer_behind_stays_awake_and_the_unchecked_one_is_caught() {
    let mut r = leader(Bug::None);
    assert_eq!(run_leader(&mut r, &[(1, 1, true), (2, 0, false)]), None);
    let mut r = leader(Bug::QuiesceUnchecked);
    assert!(run_leader(&mut r, &[(1, 1, true), (2, 0, false)]).is_some());
}

#[test]
fn quiesce_ticks_zero_never_sleeps() {
    let cfg = Config {
        quiesce_ticks: 0,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0], cfg, HardState::default(), Vec::new());
    for _ in 0..500 {
        sync_all(&mut r, Input::Tick);
    }
    assert_eq!(r.role(), Role::Leader);
    assert!(!r.quiet());
}

#[test]
fn the_leader_reports_how_far_each_peer_is_and_a_follower_refuses() {
    let r = leader(Bug::None);
    assert_eq!(
        r.answer(&Query::Progress),
        Reply::Progress {
            last: 1,
            peers: vec![(1, 1, true), (2, 0, false)],
        }
    );
    let f = follower(Bug::None);
    assert!(matches!(f.answer(&Query::Progress), Reply::Refused(_)));
}

#[test]
fn a_quiet_follower_told_its_leader_is_gone_campaigns_within_two_heartbeats() {
    let mut r = follower(Bug::None);
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, quiesce(2));
    assert!(r.quiet());
    sync_all(&mut r, Input::LeaderGone);
    assert!(!r.quiet());
    let ticks = (0..r.cfg.election_ticks)
        .position(|_| {
            sends(&sync_all(&mut r, Input::Tick))
                .iter()
                .any(|(_, m)| matches!(m, Msg::PreVote { .. }))
        })
        .expect("a pre-vote");
    let most = r.cfg.heartbeat_ticks.saturating_mul(2);
    assert!(u32::try_from(ticks).unwrap() <= most, "{ticks} ticks");
    // A leader, or a replica that is not quiet, takes no notice.
    let mut l = leader(Bug::None);
    sync_all(&mut l, Input::LeaderGone);
    assert_eq!(l.role(), Role::Leader);
}

#[test]
fn a_quiet_follower_told_by_its_leaders_node_that_it_is_stuck_campaigns() {
    let stuck = |from: NodeId, term: u64| Input::Recv {
        from,
        msg: Msg::Stuck { term },
    };
    let quiet = || {
        let mut r = follower(Bug::None);
        sync_all(&mut r, append(2, Vec::new(), 2));
        sync_all(&mut r, quiesce(2));
        assert!(r.quiet());
        r
    };
    // From another replica, or of another term: no notice.
    let mut r = quiet();
    sync_all(&mut r, stuck(2, 1));
    sync_all(&mut r, stuck(0, 2));
    assert!(r.quiet());
    assert_eq!(r.term(), 1);
    // From its leader in its term: it wakes and campaigns within two
    // heartbeats.
    sync_all(&mut r, stuck(0, 1));
    assert!(!r.quiet());
    let ticks = (0..r.cfg.election_ticks)
        .position(|_| {
            sends(&sync_all(&mut r, Input::Tick))
                .iter()
                .any(|(_, m)| matches!(m, Msg::PreVote { .. }))
        })
        .expect("a pre-vote");
    assert!(u32::try_from(ticks).unwrap() <= r.cfg.heartbeat_ticks.saturating_mul(2));
}

#[test]
fn a_woken_quiet_follower_asks_its_leader_and_campaigns_soon_after_its_lease() {
    let mut r = follower(Bug::None);
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, quiesce(2));
    let out = sync_all(
        &mut r,
        Input::Read {
            req: 1,
            query: Query::Members,
        },
    );
    // It asks its leader, which wakes and heartbeats if it lives.
    assert!(
        sends(&out)
            .iter()
            .any(|(to, m)| *to == 0 && matches!(m, Msg::Ping { term: 1 })),
        "{out:?}"
    );
    let hb = r.cfg.heartbeat_ticks;
    let ticks = (0..r.cfg.election_ticks.saturating_mul(3))
        .position(|_| {
            sends(&sync_all(&mut r, Input::Tick))
                .iter()
                .any(|(_, m)| matches!(m, Msg::PreVote { .. }))
        })
        .expect("a campaign");
    // A whole election timeout from its ask unheard, as an awake follower
    // waits, then at most a heartbeat more.
    let e = r.cfg.election_ticks;
    let ticks = u32::try_from(ticks).unwrap();
    assert!(
        ticks + 1 >= e,
        "{ticks} ticks: sooner than an awake follower"
    );
    assert!(ticks < e + hb + 1, "{ticks} ticks");
    // Its pre-vote unanswered (the other follower, woken by it, is in its
    // lease), it asks again just after that lease, not a whole timeout on.
    let again = (0..e.saturating_mul(3))
        .position(|_| {
            sends(&sync_all(&mut r, Input::Tick))
                .iter()
                .any(|(_, m)| matches!(m, Msg::PreVote { .. }))
        })
        .expect("a second round");
    let again = u32::try_from(again).unwrap();
    assert!(
        again + 1 > hb * 2,
        "{again} ticks: inside the other's lease"
    );
    assert!(again < hb * 3 + 2, "{again} ticks");
    // Once its leader is heard, its own timeout rules again.
    let mut r = follower(Bug::None);
    sync_all(&mut r, append(2, Vec::new(), 2));
    sync_all(&mut r, quiesce(2));
    sync_all(
        &mut r,
        Input::Read {
            req: 1,
            query: Query::Members,
        },
    );
    assert!(r.soon.is_some());
    sync_all(&mut r, append(2, Vec::new(), 2));
    assert!(r.soon.is_none());
    // A quiet leader asked wakes and heartbeats on its next tick.
    let mut l = leader(Bug::None);
    assert!(run_leader(&mut l, &[(1, 1, true)]).is_some());
    assert!(l.quiet());
    let term = l.term();
    sync_all(
        &mut l,
        Input::Recv {
            from: 1,
            msg: Msg::Ping { term },
        },
    );
    assert!(!l.quiet());
    let beat = (0..2).any(|_| {
        sends(&sync_all(&mut l, Input::Tick))
            .iter()
            .any(|(_, m)| matches!(m, Msg::Append { .. }))
    });
    assert!(beat, "a woken leader heartbeats at once");
    // A ping of a later term changes nothing.
    sync_all(
        &mut l,
        Input::Recv {
            from: 1,
            msg: Msg::Ping { term: term + 5 },
        },
    );
    assert_eq!((l.term(), l.role()), (term, Role::Leader));
}
