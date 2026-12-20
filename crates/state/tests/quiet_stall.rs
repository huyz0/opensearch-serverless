//! A quiet group's leader that stalls, and one that dies while its node
//! still holds its lease (ADR 0909 P8, docs/specs/ebs-state-role AC-55),
//! over 1,000 seeds: a call that reaches a follower does not depose a
//! leader stalled for 1.3 election timeouts and does replace one stalled
//! for 2.2; after a crash the first write lands within three timeouts,
//! with no split vote on even clocks when one follower is called, and no
//! later at p99 than in a group that never sleeps, also when both
//! followers are called a client's pause apart.

use oss_state::sim::{Req, Sim, SimConfig};
use oss_state::{NodeId, Op, Raft, Reply};

const SEEDS: u64 = 1_000;

fn cfg(seed: u64, drop: u64) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    cfg.raft.quiesce_ticks = 20;
    cfg.delay = (1, 3);
    cfg.drop = drop;
    cfg
}

fn idle(sim: &mut Sim, ticks: u64) {
    for _ in 0..ticks {
        sim.advance();
    }
}

fn create(key: &str) -> Req {
    Req::Op(Op::Create {
        key: key.into(),
        value: b"v".to_vec(),
        rand: 7,
    })
}

fn term(sim: &Sim, id: NodeId) -> u64 {
    sim.raft(id).map_or(0, Raft::term)
}

// The replica after `n`.
fn next(n: NodeId) -> NodeId {
    n.wrapping_add(1).checked_rem(3).unwrap_or(0)
}

fn top_term(sim: &Sim) -> u64 {
    (0..3).map(|n| term(sim, n)).max().unwrap_or(0)
}

// A quiet group whose leader stalls for `stall` ticks just as a call
// reaches a follower: the virtual time until the term moved, if it did.
fn stalled(shape: Shape, seed: u64, stall: u64) -> Option<u64> {
    stalled_with(shape, seed, stall, 20)
}

fn stalled_with(shape: Shape, seed: u64, stall: u64, quiesce: u32) -> Option<u64> {
    let mut sim = Sim::new(shape.cfg(seed, quiesce));
    idle(&mut sim, shape.skew.1.saturating_mul(150));
    assert!(quiesce == 0 || sim.quiet().len() == 3, "seed {seed}: quiet");
    let old = sim.leader().expect("a leader");
    let before = term(&sim, old);
    sim.pause(old, stall.saturating_mul(shape.skew.0));
    let start = sim.now;
    let _ = sim.ask(next(old), create("k"), 1);
    let mut took = None;
    for _ in 0..shape.skew.1.saturating_mul(300) {
        sim.advance();
        if took.is_none() && top_term(&sim) != before {
            took = Some(sim.now.saturating_sub(start));
        }
    }
    if took.is_none() {
        assert_eq!(sim.leader(), Some(old), "seed {seed}");
    }
    sim.check_quiet();
    if let Err(why) = sim.verdict() {
        panic!("seed {seed}: {why}");
    }
    took
}

const EVEN: Shape = Shape {
    skew: (10, 10),
    delay: (1, 3),
    drop: 0,
};

#[test]
fn a_leader_stalled_for_a_third_more_than_a_timeout_keeps_the_lead() {
    for seed in 0..SEEDS {
        assert_eq!(stalled(EVEN, seed, 13), None, "seed {seed}");
    }
}

// Little slack: one timeout, the second-ranked follower's stagger of a
// heartbeat and a tick, and a heartbeat of jitter to the first pre-vote,
// then two heartbeats, a tick and a heartbeat to the retry, is 22 ticks
// before link delays.
#[test]
fn a_leader_stalled_for_over_two_timeouts_is_replaced() {
    for seed in 0..SEEDS {
        assert!(
            stalled(EVEN, seed, 22).is_some(),
            "seed {seed}: never replaced"
        );
    }
}

// Asks follower `one` until the create applies, following its hint
// once as the node client does: the ticks it took.
fn first_write(sim: &mut Sim, one: NodeId, budget: u64) -> Option<u64> {
    let start = sim.now;
    let mut to = one;
    let mut n = 0_u32;
    while sim.now.saturating_sub(start) < budget {
        // A fresh key each try: an answer lost on the way is not retried.
        n = n.wrapping_add(1);
        match sim.ask(to, create(&format!("k{n}")), budget / 40) {
            Some(Reply::Swap(_)) => return Some(sim.now.saturating_sub(start)),
            Some(Reply::NotLeader(Some(l))) if to == one && sim.raft(l).is_some() => to = l,
            _ => to = one,
        }
        idle(sim, 1);
    }
    None
}

/// Clock rates and link delays of a run, in virtual time.
#[derive(Clone, Copy)]
struct Shape {
    skew: (u64, u64),
    delay: (u64, u64),
    drop: u64,
}

impl Shape {
    fn cfg(self, seed: u64, quiesce: u32) -> SimConfig {
        let mut c = cfg(seed, self.drop);
        c.skew = self.skew;
        c.delay = self.delay;
        c.fsync = self.delay;
        c.client_timeout = self.skew.1.saturating_mul(120);
        c.raft.quiesce_ticks = quiesce;
        c
    }
}

// Crashes a group's leader and sends a call to one follower (and with
// `both` a call to the other in the same tick, as a client retrying
// across members does): with quiescing off at once (the group elects on
// its own), with it on after the group went quiet. The virtual time from
// the call to the first write, sorted, and how many runs took more than
// one election.
fn after_crash(shape: Shape, quiesce: u32, both: bool) -> (Vec<u64>, u64) {
    let mut took = Vec::new();
    let mut split = 0_u64;
    for seed in 0..SEEDS {
        let mut sim = Sim::new(shape.cfg(seed, quiesce));
        idle(&mut sim, shape.skew.1.saturating_mul(150));
        let Some(old) = sim.leader() else {
            continue;
        };
        assert!(quiesce == 0 || sim.quiet().len() == 3, "seed {seed}");
        let before = top_term(&sim);
        sim.crash(old);
        let budget = shape.skew.1.saturating_mul(400);
        if both {
            // The node client asks the next member after a NotLeader with
            // a pause of 160 ms: 1.6 ticks.
            let _ = sim.ask(next(old), create("first"), 1);
            idle(&mut sim, shape.skew.0.saturating_mul(16) / 10);
            let _ = sim.ask(next(next(old)), create("other"), 1);
        }
        let t = first_write(&mut sim, next(old), budget);
        took.push(t.unwrap_or_else(|| panic!("seed {seed}: no write")));
        if top_term(&sim) > before.saturating_add(1) {
            split = split.saturating_add(1);
        }
        if let Err(why) = sim.verdict() {
            panic!("seed {seed}: {why}");
        }
    }
    took.sort_unstable();
    (took, split)
}

fn pct(took: &[u64], p: usize) -> u64 {
    let i = took.len().saturating_mul(p) / 100;
    took.get(i.min(took.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0)
}

#[test]
fn after_a_lease_live_crash_the_first_write_lands_within_a_timeout_and_a_retry() {
    let shapes = [
        (
            "even clocks",
            Shape {
                skew: (10, 10),
                delay: (1, 3),
                drop: 0,
            },
        ),
        (
            "clocks 20% apart",
            Shape {
                skew: (10, 12),
                delay: (1, 3),
                drop: 0,
            },
        ),
        (
            "2% loss",
            Shape {
                skew: (10, 12),
                delay: (1, 3),
                drop: 20,
            },
        ),
        (
            "clocks 3x apart, slow links",
            Shape {
                skew: (1, 3),
                delay: (1, 3),
                drop: 0,
            },
        ),
    ];
    for (name, shape) in shapes {
        let mut p99 = [0; 2];
        for (slot, q) in [0_u32, 20].into_iter().enumerate() {
            let (took, split) = after_crash(shape, q, false);
            let tick = shape.skew.0;
            println!(
                "{name}, quiesce {q}: first write p50 {} p99 {} max {} (tenths of a tick); {split} of {} took more than one election",
                pct(&took, 50).saturating_mul(10) / tick,
                pct(&took, 99).saturating_mul(10) / tick,
                pct(&took, 100).saturating_mul(10) / tick,
                took.len()
            );
            if let Some(p) = p99.get_mut(slot) {
                *p = pct(&took, 99);
            }
            if q > 0 && shape.drop == 0 && shape.skew.0 >= 10 {
                // One timeout, a pre-vote retry after the peer's two
                // heartbeats of lease, jitter, and the write itself.
                let bound = tick.saturating_mul(30);
                assert!(pct(&took, 100) <= bound, "{name}: {took:?}");
                assert_eq!(split, 0, "{name}");
            }
        }
        // No worse at the tail than a group that never sleeps.
        assert!(p99[1] <= p99[0], "{name}: p99 {p99:?}");
        // Both followers woken at once: they may split one vote, and the
        // tail is still no worse than off.
        let (took, split) = after_crash(shape, 20, true);
        println!(
            "{name}, quiesce 20, both followers called: first write p50 {} p99 {} max {}; {split} of {} took more than one election",
            pct(&took, 50).saturating_mul(10) / shape.skew.0,
            pct(&took, 99).saturating_mul(10) / shape.skew.0,
            pct(&took, 100).saturating_mul(10) / shape.skew.0,
            took.len()
        );
        assert!(pct(&took, 99) <= p99[0], "{name}: both called, {took:?}");
    }
}
