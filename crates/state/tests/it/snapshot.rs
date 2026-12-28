//! Snapshots, compaction and InstallSnapshot under simulation
//! (docs/specs/ebs-state-role AC-16 to AC-20).

use oss_state::sim::{Chaos, Sim, SimConfig, SnapBug};

fn chaos() -> Chaos {
    Chaos {
        crash: 6,
        member: 0,
        down: (5, 80),
        partition: 15,
    }
}

fn rough(seed: u64) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    cfg.drop = 60;
    cfg.dup = 40;
    cfg.delay = (1, 8);
    cfg.segment_bytes = 1_024;
    cfg.sync_fail = 3;
    cfg.snapshot_every = 12;
    cfg.snapshot_chunk = 150;
    cfg
}

fn run(cfg: SimConfig, ticks: u64) -> (Sim, Result<(), String>) {
    let mut sim = Sim::new(cfg);
    sim.add_clients(5);
    sim.run(ticks, 6, &chaos());
    sim.settle(3_000);
    sim.check_logs();
    sim.check_feeds();
    let verdict = sim.verdict();
    (sim, verdict)
}

#[test]
fn a_calm_group_snapshots_and_stays_linearizable() {
    let mut cfg = SimConfig::new(1);
    cfg.snapshot_every = 20;
    cfg.segment_bytes = 1_024;
    let mut sim = Sim::new(cfg);
    sim.add_clients(4);
    sim.run(3_000, 6, &Chaos::default());
    sim.settle(1_000);
    sim.verdict().unwrap();
    assert!(sim.snapshots().0 > 10, "{:?}", sim.snapshots());
}

#[test]
fn chaos_with_snapshots_installs_and_stays_linearizable() {
    let (mut taken, mut installed) = (0, 0);
    for seed in 0..40 {
        let (sim, verdict) = run(rough(seed), 3_000);
        if let Err(why) = verdict {
            panic!("seed {seed}: {why}");
        }
        taken += sim.snapshots().0;
        installed += sim.snapshots().1;
    }
    assert!(taken > 200, "{taken}");
    assert!(installed > 5, "{installed}");
}

#[test]
fn five_replicas_with_snapshots() {
    for seed in 200..215 {
        let mut cfg = rough(seed);
        cfg.nodes = 5;
        let (_, verdict) = run(cfg, 3_000);
        if let Err(why) = verdict {
            panic!("seed {seed}: {why}");
        }
    }
}

fn caught(bug: SnapBug) -> Option<u64> {
    (0..120).find(|seed| {
        let mut cfg = rough(*seed);
        cfg.snap_bug = bug;
        run(cfg, 3_000).1.is_err()
    })
}

#[test]
fn compacting_before_the_snapshot_is_durable_is_caught() {
    assert!(caught(SnapBug::CompactBeforeDurable).is_some());
}

#[test]
fn trusting_a_snapshot_without_a_trailer_is_caught() {
    assert!(caught(SnapBug::TrustTornSnapshot).is_some());
}

#[test]
fn failing_disks_stop_replicas_and_they_come_back_from_their_snapshots() {
    for seed in 300..330 {
        let mut cfg = rough(seed);
        cfg.sync_fail = 40;
        let (_, verdict) = run(cfg, 3_000);
        if let Err(why) = verdict {
            panic!("seed {seed}: {why}");
        }
    }
}
