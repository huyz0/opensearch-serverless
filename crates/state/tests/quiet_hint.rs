//! A caller that could not reach a quiet group's leader tells the follower
//! it reaches next (ADR 0909 P5), over many seeds: with the leader live the
//! hinted follower's early pre-vote changes neither leader nor term; with
//! the leader crashed both followers, each told as a client's call reaches
//! it, elect sooner than when not told, at the median and p99.

use oss_state::sim::{Req, Sim, SimConfig};
use oss_state::{NodeId, Op, Query, Raft, Reply, Role};

const SEEDS: u64 = 500;
// Virtual time a tick takes, on even clocks.
const TICK: u64 = 10;

fn sim(seed: u64) -> Sim {
    let mut cfg = SimConfig::new(seed);
    cfg.raft.quiesce_ticks = 20;
    cfg.skew = (TICK, TICK);
    cfg.delay = (1, 3);
    cfg.fsync = (1, 3);
    cfg.client_timeout = TICK.saturating_mul(120);
    let mut sim = Sim::new(cfg);
    for _ in 0..TICK.saturating_mul(150) {
        sim.advance();
    }
    assert_eq!(sim.quiet().len(), 3, "seed {seed}: quiet");
    sim
}

fn next(n: NodeId) -> NodeId {
    n.wrapping_add(1).checked_rem(3).unwrap_or(0)
}

fn term(sim: &Sim, id: NodeId) -> u64 {
    sim.raft(id).map_or(0, Raft::term)
}

fn read() -> Req {
    Req::Query(Query::Get { key: "k".into() })
}

#[test]
fn a_live_leader_keeps_the_lead_and_its_term_when_a_follower_is_told_it_was_unreached() {
    for seed in 0..SEEDS {
        let mut sim = sim(seed);
        let old = sim.leader().expect("a leader");
        let before = term(&sim, old);
        for f in [next(old), next(next(old))] {
            sim.tell_unreached(f, &[old]);
            let _ = sim.ask(f, read(), 1);
        }
        for _ in 0..TICK.saturating_mul(300) {
            sim.advance();
        }
        assert_eq!(sim.leader(), Some(old), "seed {seed}");
        assert_eq!(term(&sim, old), before, "seed {seed}");
        if let Err(why) = sim.verdict() {
            panic!("seed {seed}: {why}");
        }
    }
}

// Crashes the leader of a quiet group; a client asks each follower in
// turn, a pause of 1.6 ticks apart, saying (with `hint`) it could not reach
// the leader: the virtual times from the crash to a new leader, sorted.
fn after_crash(hint: bool) -> Vec<u64> {
    let mut took = Vec::new();
    for seed in 0..SEEDS {
        let mut sim = sim(seed);
        let old = sim.leader().expect("a leader");
        sim.crash(old);
        let start = sim.now;
        for (i, f) in [next(old), next(next(old))].into_iter().enumerate() {
            if i == 1 {
                for _ in 0..TICK.saturating_mul(16) / 10 {
                    sim.advance();
                }
            }
            if hint {
                sim.tell_unreached(f, &[old]);
            }
            let _ = sim.ask(f, read(), 1);
        }
        let led = |sim: &Sim| {
            [next(old), next(next(old))]
                .iter()
                .any(|n| sim.raft(*n).is_some_and(|r| r.role() == Role::Leader))
        };
        while !led(&sim) {
            assert!(
                sim.now.saturating_sub(start) < TICK.saturating_mul(1_000),
                "seed {seed}: no leader"
            );
            sim.advance();
        }
        took.push(sim.now.saturating_sub(start));
        let write = Req::Op(Op::Create {
            key: "w".into(),
            value: b"v".to_vec(),
            rand: 7,
        });
        let leader = sim.leader().expect("a leader");
        let answer = sim.ask(leader, write, TICK.saturating_mul(40));
        assert!(matches!(answer, Some(Reply::Swap(_))), "seed {seed}");
        if let Err(why) = sim.verdict() {
            panic!("seed {seed}: {why}");
        }
    }
    took.sort_unstable();
    took
}

fn pct(sorted: &[u64], p: usize) -> u64 {
    let at = sorted.len().saturating_mul(p).checked_div(100).unwrap_or(0);
    sorted[at.min(sorted.len().saturating_sub(1))]
}

#[test]
fn followers_told_their_crashed_leader_was_unreached_elect_sooner() {
    let (hinted, plain) = (after_crash(true), after_crash(false));
    println!(
        "new leader after a crash, ticks p50/p99/max: hinted {}/{}/{}, not {}/{}/{}",
        pct(&hinted, 50) / TICK,
        pct(&hinted, 99) / TICK,
        hinted.last().copied().unwrap_or(0) / TICK,
        pct(&plain, 50) / TICK,
        pct(&plain, 99) / TICK,
        plain.last().copied().unwrap_or(0) / TICK
    );
    assert!(pct(&hinted, 50) < pct(&plain, 50));
    assert!(pct(&hinted, 99) <= pct(&plain, 99));
}
