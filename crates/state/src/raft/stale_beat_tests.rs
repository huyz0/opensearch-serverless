//! A heartbeat overtaken by its leader's order to go quiet (ADR 0909 P5):
//! a quiet follower drops it, and still wakes for anything newer.

use super::tests::sync_all;
use super::*;

fn beat(commit: u64, ctx: u64) -> Input {
    Input::Recv {
        from: 0,
        msg: Msg::Append {
            term: 1,
            prev_index: 2,
            prev_term: 1,
            entries: Vec::new(),
            commit,
            ctx,
        },
    }
}

// A follower of leader 0 in term 1 that heard heartbeats up to `ctx` 5
// and went quiet holding entries 1 and 2, both committed.
fn quiet_follower() -> Raft {
    let cfg = Config {
        quiesce_ticks: 4,
        ..Config::default()
    };
    let mut r = Raft::new(1, vec![0, 1, 2], cfg, HardState::default(), Vec::new());
    let entries = (1..=2)
        .map(|index| Entry {
            term: 1,
            index,
            op: Op::Noop,
        })
        .collect();
    sync_all(
        &mut r,
        Input::Recv {
            from: 0,
            msg: Msg::Append {
                term: 1,
                prev_index: 0,
                prev_term: 0,
                entries,
                commit: 2,
                ctx: 5,
            },
        },
    );
    sync_all(
        &mut r,
        Input::Recv {
            from: 0,
            msg: Msg::Quiesce { term: 1, index: 2 },
        },
    );
    assert!(r.quiet());
    r
}

#[test]
fn an_older_heartbeat_arriving_after_the_order_to_go_quiet_is_dropped() {
    let mut r = quiet_follower();
    for ctx in [3, 5] {
        let out = sync_all(&mut r, beat(2, ctx));
        assert!(r.quiet(), "ctx {ctx}: stays quiet");
        assert!(out.is_empty(), "ctx {ctx}: no answer");
    }
}

#[test]
fn a_newer_heartbeat_or_commit_still_wakes_a_quiet_follower() {
    let mut r = quiet_follower();
    sync_all(&mut r, beat(2, 6));
    assert!(!r.quiet(), "a newer ctx is a woken leader");
    let mut r = quiet_follower();
    // Commit 2 is all it holds: a higher one is news (and is refused as
    // a gap, but it wakes).
    sync_all(&mut r, beat(3, 5));
    assert!(!r.quiet(), "a newer commit");
}

#[test]
fn a_leader_woken_from_quiet_heartbeats_with_a_newer_ctx() {
    let cfg = Config {
        quiesce_ticks: 2,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0], cfg, HardState::default(), Vec::new());
    for _ in 0..100 {
        sync_all(&mut r, Input::Tick);
    }
    assert_eq!(r.role(), Role::Leader);
    assert!(r.quiet(), "a lone leader sleeps");
    let (before, term) = (r.ctx, r.term());
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::Ping { term },
        },
    );
    assert!(!r.quiet());
    assert!(r.ctx > before, "{} then {}", before, r.ctx);
}
