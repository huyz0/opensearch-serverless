//! Quiet groups under simulation (ADR 0909 P5, docs/specs/ebs-state-role
//! AC-51): an idle group stops sending, wakes for the next call, elects on
//! the first call after its leader died, stays linearizable through
//! crashes, keeps its leader through a follower's restart, and each planted
//! fault is caught.

use oss_state::sim::{Chaos, Req, Sim, SimConfig};
use oss_state::{Bug, NodeId, Op, Reply};

fn quiet_cfg(seed: u64, bug: Bug) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    cfg.raft.quiesce_ticks = 20;
    cfg.raft.bug = bug;
    cfg
}

fn idle(sim: &mut Sim, ticks: u64) {
    for _ in 0..ticks {
        sim.advance();
    }
}

fn create(key: &str, rand: u64) -> Req {
    Req::Op(Op::Create {
        key: key.into(),
        value: b"v".to_vec(),
        rand,
    })
}

// Asks the up replicas in turn, following no hint, until one applies the
// create; the ticks it took, or `None` past `budget`.
fn first_call(sim: &mut Sim, up: &[NodeId], key: &str, budget: u64) -> Option<u64> {
    let start = sim.now;
    let mut turn = 0_usize;
    while sim.now.saturating_sub(start) < budget {
        let node = up[turn.checked_rem(up.len()).unwrap_or(0)];
        turn = turn.wrapping_add(1);
        if let Some(Reply::Swap(_)) = sim.ask(node, create(key, 9), 10) {
            return Some(sim.now.saturating_sub(start));
        }
        idle(sim, 2);
    }
    None
}

#[test]
fn an_idle_group_goes_quiet_sends_nothing_and_wakes_for_the_next_call() {
    let mut sim = Sim::new(quiet_cfg(1, Bug::None));
    sim.add_clients(3);
    sim.run(800, 4, &Chaos::default());
    sim.settle(500);
    idle(&mut sim, 200);
    assert_eq!(sim.quiet().len(), 3, "every replica is quiet");
    let sent = sim.sent();
    idle(&mut sim, 2_000);
    assert_eq!(sim.sent(), sent, "a quiet group sends nothing");
    let leader = sim.leader().expect("still leads while quiet");
    let answer = sim.ask(leader, create("after", 3), 50);
    assert!(matches!(answer, Some(Reply::Swap(_))), "{answer:?}");
    assert!(sim.quiet().is_empty(), "the call woke the group");
    idle(&mut sim, 200);
    assert_eq!(sim.quiet().len(), 3, "and it goes quiet again");
    sim.check_quiet();
    sim.verdict().unwrap();
}

#[test]
fn a_quiet_group_whose_leader_died_elects_on_the_first_call() {
    for seed in 0..20 {
        let mut sim = Sim::new(quiet_cfg(seed, Bug::None));
        idle(&mut sim, 300);
        assert_eq!(sim.quiet().len(), 3, "seed {seed}");
        let old = sim.leader().expect("a leader");
        sim.crash(old);
        idle(&mut sim, 500);
        assert!(
            sim.leader().is_none_or(|l| l == old),
            "seed {seed}: nobody woke"
        );
        let up: Vec<NodeId> = (0..3).filter(|n| *n != old).collect();
        let took = first_call(&mut sim, &up, "k", 400);
        // One election timeout (10 to 20 ticks) and a few calls.
        assert!(took.is_some_and(|t| t < 120), "seed {seed}: {took:?}");
        sim.verdict().unwrap();
    }
}

#[test]
fn quiet_spells_between_crashes_and_partitions_stay_linearizable() {
    for seed in 0..30 {
        let mut cfg = quiet_cfg(seed, Bug::None);
        cfg.drop = 30;
        cfg.dup = 20;
        cfg.delay = (1, 5);
        let mut sim = Sim::new(cfg);
        sim.add_clients(3);
        for round in 0..6_u64 {
            sim.run(250, 5, &Chaos::default());
            idle(&mut sim, 150);
            let victim = NodeId::try_from(round % 3).unwrap_or(0);
            if round % 2 == 0 {
                sim.crash(victim);
            } else {
                sim.block_both(victim, (victim + 1) % 3);
            }
            idle(&mut sim, 150);
            sim.check_quiet();
            sim.heal();
            sim.restart(victim);
        }
        let before = sim.answered_ops();
        sim.run(400, 5, &Chaos::default());
        sim.settle(2_000);
        assert!(sim.answered_ops() > before + 20, "seed {seed}: no progress");
        sim.check_logs();
        if let Err(why) = sim.verdict() {
            panic!("seed {seed}: {why}");
        }
    }
}

#[test]
fn a_quiet_follower_that_will_not_wake_for_a_vote_is_caught() {
    let stuck = (0..10).any(|seed| {
        let mut sim = Sim::new(quiet_cfg(seed, Bug::NoWakeOnVote));
        idle(&mut sim, 300);
        let Some(old) = sim.leader() else {
            return false;
        };
        sim.crash(old);
        // The call reaches one follower only: it must win the other's vote.
        let one = [(old + 1) % 3];
        first_call(&mut sim, &one, "k", 400).is_none()
    });
    assert!(stuck);
}

#[test]
fn a_follower_restarting_in_a_quiet_group_does_not_change_the_leader() {
    for seed in 0..20 {
        let mut sim = Sim::new(quiet_cfg(seed, Bug::None));
        idle(&mut sim, 300);
        let leader = sim.leader().expect("a leader");
        let term = sim.raft(leader).map(oss_state::Raft::term);
        let follower = (leader + 1) % 3;
        sim.crash(follower);
        sim.restart(follower);
        idle(&mut sim, 400);
        assert_eq!(sim.leader(), Some(leader), "seed {seed}");
        assert_eq!(
            sim.raft(leader).map(oss_state::Raft::term),
            term,
            "seed {seed}"
        );
        sim.check_quiet();
        sim.verdict().unwrap();
    }
}

// Quiet the moment it is idle, over a slow network that reorders and
// loses messages, checking every tick: whether a replica was ever caught
// asleep behind with nothing on its way to wake it.
fn asleep_behind(seed: u64, bug: Bug) -> bool {
    let mut cfg = quiet_cfg(seed, bug);
    cfg.raft.quiesce_ticks = 1;
    cfg.delay = (1, 8);
    cfg.drop = 150;
    let mut sim = Sim::new(cfg);
    sim.add_clients(2);
    for _ in 0..10 {
        sim.run(40, 3, &Chaos::default());
        for _ in 0..40 {
            sim.advance();
            sim.check_quiet();
        }
    }
    !sim.violations().is_empty()
}

#[test]
fn a_replica_going_quiet_behind_the_commit_is_caught_and_the_checked_one_never_is() {
    assert!((0..40).any(|seed| asleep_behind(seed, Bug::QuiesceUnchecked)));
    for seed in 0..40 {
        assert!(!asleep_behind(seed, Bug::None), "seed {seed}");
    }
}
