//! The group under simulation: calm, under chaos, and with each planted
//! fault (docs/specs/ebs-state-role AC-1 to AC-5).

use oss_state::sim::{Chaos, Req, Sim, SimConfig};
use oss_state::{Bug, Op};

fn chaos() -> Chaos {
    Chaos {
        crash: 6,
        member: 0,
        down: (5, 60),
        partition: 15,
    }
}

fn rough(seed: u64, nodes: usize, bug: Bug) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    cfg.nodes = nodes;
    cfg.drop = 60;
    cfg.dup = 40;
    cfg.delay = (1, 8);
    cfg.raft.bug = bug;
    // Small segments so the log rolls, and now and then a failed fsync.
    cfg.segment_bytes = 2_048;
    cfg.sync_fail = 3;
    cfg
}

fn run(cfg: SimConfig, ticks: u64, chaos: &Chaos) -> (Sim, Result<(), String>) {
    let mut sim = Sim::new(cfg);
    sim.add_clients(5);
    sim.run(ticks, 6, chaos);
    sim.settle(2_000);
    sim.check_logs();
    sim.check_feeds();
    let verdict = sim.verdict();
    (sim, verdict)
}

#[test]
fn a_calm_group_answers_and_is_linearizable() {
    let (sim, verdict) = run(SimConfig::new(1), 3_000, &Chaos::default());
    verdict.unwrap();
    assert!(sim.answered_ops() > 300, "{}", sim.answered_ops());
}

#[test]
fn a_single_replica_and_five_replicas_work() {
    for nodes in [1, 5] {
        let mut cfg = SimConfig::new(7);
        cfg.nodes = nodes;
        let (sim, verdict) = run(cfg, 2_000, &Chaos::default());
        verdict.unwrap();
        assert!(sim.answered_ops() > 100, "{nodes}: {}", sim.answered_ops());
    }
}

#[test]
fn a_rough_network_with_crashes_and_partitions_stays_linearizable() {
    for seed in 0..40 {
        let (sim, verdict) = run(rough(seed, 3, Bug::None), 2_500, &chaos());
        if let Err(why) = verdict {
            panic!("seed {seed}: {why}");
        }
        assert!(sim.violations().is_empty(), "seed {seed}");
    }
}

#[test]
fn five_replicas_survive_the_same_roughness() {
    for seed in 100..120 {
        let (_, verdict) = run(rough(seed, 5, Bug::None), 2_500, &chaos());
        if let Err(why) = verdict {
            panic!("seed {seed}: {why}");
        }
    }
}

#[test]
fn the_group_makes_progress_after_the_chaos_stops() {
    let mut sim = Sim::new(rough(3, 3, Bug::None));
    sim.add_clients(3);
    sim.run(1_500, 4, &chaos());
    sim.settle(2_000);
    let before = sim.answered_ops();
    sim.run(500, 4, &Chaos::default());
    assert!(sim.answered_ops() > before + 20);
    sim.verdict().unwrap();
}

fn caught(bug: Bug) -> bool {
    (0..400).any(|seed| {
        let (sim, verdict) = run(rough(seed, 3, bug), 4_000, &chaos());
        verdict.is_err() || !sim.violations().is_empty()
    })
}

#[test]
fn a_follower_keeping_an_entry_that_conflicts_is_caught() {
    assert!(caught(Bug::KeepConflicting));
}

#[test]
fn answering_before_the_persist_is_synced_is_caught() {
    assert!(caught(Bug::UngatedReplies));
}

#[test]
fn a_vote_that_is_never_written_down_is_caught() {
    assert!(caught(Bug::ForgetVote));
}

/// Writes `a` on the leader, cuts the leader off, waits for another to
/// lead, overwrites `a` there, then reads `a` from the old leader while it
/// still thinks it leads. Returns whether that window opened and, if so,
/// whether the old leader answered with the stale value.
fn stale_read(seed: u64, bug: Bug) -> Option<bool> {
    let mut cfg = SimConfig::new(seed);
    cfg.raft.bug = bug;
    let mut sim = Sim::new(cfg);
    for _ in 0..80 {
        sim.advance();
    }
    let old = sim.leader()?;
    let Some(oss_state::Reply::Swap(oss_blob::SwapOutcome::Applied(g))) = sim.ask(
        old,
        Req::Op(Op::Create {
            key: "a".into(),
            value: b"1".to_vec(),
            rand: 5,
        }),
        50,
    ) else {
        return None;
    };
    for other in 0..3 {
        if other != old {
            sim.block_both(old, other);
        }
    }
    // The old leader's clock stops while the others elect and write, and
    // through the read: what it was sent is held, so it still thinks it
    // leads and only a read without the quorum round can answer. A pause,
    // not luck in the timing, holds the window open.
    sim.pause(old, 100_000);
    let mut new = None;
    for _ in 0..200 {
        sim.advance();
        new = sim.leader().filter(|l| *l != old);
        if new.is_some() {
            break;
        }
    }
    let new = new?;
    sim.ask(
        new,
        Req::Op(Op::Swap {
            key: "a".into(),
            expected: g,
            value: b"2".to_vec(),
            rand: 6,
        }),
        60,
    )?;
    sim.pause(old, 0);
    if sim.raft(old)?.role() != oss_state::Role::Leader {
        return None;
    }
    let read = sim.ask(
        old,
        Req::Query(oss_state::Query::Get { key: "a".into() }),
        30,
    );
    Some(matches!(read, Some(oss_state::Reply::Value(Some((_, v)))) if v == b"1"))
}

#[test]
fn a_deposed_leader_never_answers_a_stale_read() {
    let mut opened = 0;
    for seed in 0..60 {
        if let Some(stale) = stale_read(seed, Bug::None) {
            opened += 1;
            assert!(!stale, "seed {seed}");
        }
    }
    eprintln!("window opened in {opened} of 60 seeds");
    assert_eq!(opened, 60, "the pause holds the window open");
}

#[test]
fn the_stale_read_is_served_without_the_quorum_round() {
    let hit = (0..200).any(|seed| stale_read(seed, Bug::ReadWithoutQuorum) == Some(true));
    assert!(hit);
}

#[test]
fn one_seed_makes_one_run() {
    let digest = |seed| {
        let (sim, _) = run(rough(seed, 3, Bug::None), 1_500, &chaos());
        (
            sim.answered_ops(),
            sim.recorded(),
            (0..3)
                .filter_map(|i| sim.raft(i))
                .map(|r| (r.term(), r.digest(), r.applied_index()))
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(digest(21), digest(21));
    assert_ne!(digest(21), digest(22));
}

#[test]
fn the_crate_makes_no_object_store_request() {
    // The state role keeps its registers on its own disks: it names no
    // store type, only the register vocabulary.
    fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                scan(&p, hits);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let file = std::fs::File::open(&p).unwrap();
                for line in std::io::BufRead::lines(std::io::BufReader::new(file)) {
                    let line = line.unwrap();
                    for word in ["BlobStore", "S3Store", "FsStore", "Emulator"] {
                        if line.contains(word) {
                            hits.push(format!("{}: {word}", p.display()));
                        }
                    }
                }
            }
        }
    }
    let mut hits = Vec::new();
    scan(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut hits,
    );
    assert!(hits.is_empty(), "{hits:?}");
}

fn caught_wal(bug: oss_state::wal::WalBug) -> bool {
    (0..400).any(|seed| {
        let mut cfg = rough(seed, 3, Bug::None);
        cfg.wal_bug = bug;
        let (sim, verdict) = run(cfg, 4_000, &chaos());
        verdict.is_err() || !sim.violations().is_empty()
    })
}

#[test]
fn a_sync_that_does_not_sync_is_caught() {
    assert!(caught_wal(oss_state::wal::WalBug::SkipSync));
}

#[test]
fn a_new_segment_not_made_durable_is_caught() {
    assert!(caught_wal(oss_state::wal::WalBug::NoDirSyncOnRoll));
}

#[test]
fn a_truncation_never_written_is_caught() {
    assert!(caught_wal(oss_state::wal::WalBug::DropTruncate));
}
