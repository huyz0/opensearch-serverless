//! Membership change under simulation (docs/specs/ebs-state-role AC-28):
//! a rolling replacement of every original voter under crashes,
//! partitions, lost messages, snapshots and a failing disk, and each
//! planted fault.

use oss_state::sim::{Chaos, Sim, SimConfig, SnapBug};
use oss_state::{Bug, Reply};

fn chaos(member: u64) -> Chaos {
    Chaos {
        crash: 5,
        down: (5, 60),
        member,
        partition: 12,
    }
}

fn rough(seed: u64, bug: Bug) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    // Three voters at the start and three slots that join later.
    cfg.nodes = 6;
    cfg.bootstrap = 3;
    cfg.drop = 50;
    cfg.dup = 30;
    cfg.delay = (1, 8);
    cfg.raft.bug = bug;
    cfg.segment_bytes = 2_048;
    cfg.sync_fail = 2;
    cfg.snapshot_every = 14;
    cfg.snapshot_chunk = 300;
    cfg.raft.feed_events = 50;
    cfg
}

fn run(cfg: SimConfig, ticks: u64) -> (Sim, Result<(), String>) {
    let mut sim = Sim::new(cfg);
    sim.add_clients(4);
    sim.run(ticks, 5, &chaos(8));
    sim.settle(3_000);
    sim.check_logs();
    sim.check_feeds();
    sim.check_members();
    let verdict = sim.verdict();
    (sim, verdict)
}

#[test]
fn a_calm_group_replaces_its_voters_one_at_a_time_and_stays_linearizable() {
    let mut cfg = SimConfig::new(5);
    cfg.nodes = 6;
    cfg.bootstrap = 3;
    let mut sim = Sim::new(cfg);
    sim.add_clients(3);
    sim.run(
        6_000,
        4,
        &Chaos {
            member: 20,
            ..Chaos::default()
        },
    );
    sim.settle(2_000);
    sim.check_members();
    sim.verdict().unwrap();
    let leader = sim.leader().expect("a leader");
    let members = sim.members_of(leader).expect("a leader's members");
    // Every original voter was replaced by a joiner.
    assert!(members.voters.iter().all(|id| *id >= 3), "{members:?}");
    assert_eq!(members.voters.len(), 3, "{members:?}");
    assert!(sim.answered_ops() > 100, "{}", sim.answered_ops());
}

#[test]
fn replacing_voters_under_crashes_partitions_and_snapshots_stays_linearizable() {
    for seed in 0..40 {
        let (sim, verdict) = run(rough(seed, Bug::None), 4_000);
        if let Err(why) = verdict {
            panic!("seed {seed}: {why}");
        }
        assert!(sim.violations().is_empty(), "seed {seed}");
    }
}

#[test]
fn a_joiner_with_no_configuration_never_becomes_a_leader_by_itself() {
    let mut cfg = SimConfig::new(9);
    cfg.nodes = 4;
    cfg.bootstrap = 3;
    let mut sim = Sim::new(cfg);
    for _ in 0..400 {
        sim.advance();
    }
    assert_ne!(sim.leader(), Some(3));
    assert!(sim.members_of(3).is_some_and(|m| m.voters.is_empty()));
}

fn caught(bug: Bug) -> bool {
    (0..300).any(|seed| {
        let (sim, verdict) = run(rough(seed, bug), 4_000);
        verdict.is_err() || !sim.violations().is_empty()
    })
}

#[test]
fn counting_learners_in_quorums_is_caught() {
    assert!(caught(Bug::LearnersCount));
}

#[test]
fn two_changes_in_flight_are_caught() {
    assert!(caught(Bug::TwoInFlight));
}

#[test]
fn a_change_before_the_term_committed_is_caught() {
    assert!(caught(Bug::NoTermGuard));
}

#[test]
fn a_cut_log_that_keeps_its_configuration_is_caught() {
    assert!(caught(Bug::NoRevert));
}

#[test]
fn promoting_a_learner_that_has_not_caught_up_is_caught() {
    assert!(caught(Bug::PromoteEarly));
}

#[test]
fn a_snapshot_that_carries_a_change_not_yet_committed_is_caught() {
    let found = (0..300).any(|seed| {
        let mut cfg = rough(seed, Bug::None);
        cfg.snap_bug = SnapBug::ConfigNotAtIndex;
        let (sim, _) = run(cfg, 4_000);
        sim.violations()
            .iter()
            .any(|v| v.contains("disagree on the configuration"))
    });
    assert!(
        found,
        "the net did not see a snapshot with the wrong configuration"
    );
    // The same seeds without the fault never disagree on a configuration.
    for seed in 0..300 {
        let (sim, _) = run(rough(seed, Bug::None), 4_000);
        assert!(
            sim.violations()
                .iter()
                .all(|v| !v.contains("disagree on the configuration")),
            "seed {seed}: {:?}",
            sim.violations()
        );
    }
}

#[test]
fn a_refused_change_says_why() {
    let mut sim = Sim::new(SimConfig::new(2));
    for _ in 0..80 {
        sim.advance();
    }
    let leader = sim.leader().expect("a leader");
    let reply = sim.ask(
        leader,
        oss_state::sim::Req::Op(oss_state::Op::Member(
            oss_state::members::MemberOp::Promote { id: 9 },
        )),
        100,
    );
    assert!(matches!(reply, Some(Reply::Refused(_))), "{reply:?}");
}
