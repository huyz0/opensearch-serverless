//! A deterministic simulation of the Rust follower in a cluster managed by
//! scripted Java-like managers: joining, publication and commit, manager
//! failover, a partition and rejoin, a stale-term publication, the fault
//! detection timings the stock settings give, and a state the follower
//! cannot read. Each scenario runs over many seeds; a seed replays the
//! same trace.
// ARITH: simulated times, counters and versions stay far below their types' bounds in a test.
#![allow(clippy::arithmetic_side_effects)]

mod manager;
mod nodes;
pub(crate) mod toy;
mod world;

use oss_stock_coordination::wire::{Publication, RejectionKind, encode, write_state_payload};
use oss_stock_coordination::{CoordinationSettings, Mode};
use oss_transport::stream::TaskId;

use nodes::R1;
use world::{Cut, World};

const SEEDS: u64 = 24;

fn settings() -> CoordinationSettings {
    CoordinationSettings::default()
}

fn joined(seed: u64, settings: CoordinationSettings) -> World {
    let mut world = World::new(seed, settings);
    world.follower.start(0);
    world.run_until(5_000);
    assert!(
        world.settled_on(0),
        "seed {seed}: joined m1: {:?}",
        world.log
    );
    world
}

#[test]
fn the_follower_joins_the_manager_and_applies_its_state() {
    for seed in 0..SEEDS {
        let world = joined(seed, settings());
        assert_eq!(world.follower.mode(), Some(Mode::Follower));
        assert_eq!(world.follower.current_term(), 1);
        let applied = world.applied().unwrap();
        assert!(applied.nodes.iter().any(|n| n.ephemeral_id == R1));
        assert!(world.follower.accepted().committed);
        assert!(!world.follower.join_pending(), "the join was answered");
        // The join started at once: well under a second of simulated time.
        let followed_at = world
            .modes
            .iter()
            .find(|(_, m)| m.starts_with("Follower"))
            .unwrap()
            .0;
        assert!(
            followed_at < 1_000,
            "seed {seed}: followed at {followed_at}"
        );
    }
}

#[test]
fn every_publication_is_applied_once_in_order() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        for step in 0..30 {
            let now = world.now;
            world.managers[0].update(now);
            world.run_until(now + 50 + step);
        }
        world.run_until(world.now + 2_000);
        assert!(world.settled_on(0), "seed {seed}");
        let versions: Vec<i64> = world
            .follower
            .applier()
            .applied
            .iter()
            .map(|s| s.version)
            .collect();
        assert!(
            versions.windows(2).all(|w| w[0] < w[1]),
            "seed {seed}: {versions:?}"
        );
        assert_eq!(*versions.last().unwrap(), world.managers[0].state.version);
        // No node was removed: the follower checks all answered.
        assert!(world.managers[0].removed.is_empty(), "seed {seed}");
    }
}

#[test]
fn a_diff_without_its_base_is_refused_and_the_full_state_follows() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        // The manager believes the follower has a state it does not.
        let state = world.managers[0].state.clone();
        let mut ghost = state.clone();
        ghost.uuid = "never-sent".into();
        world.managers[0].update(world.now);
        world.run_until(world.now + 1_000);
        let before = world.follower.applier().applied.len();
        let diff = Publication::diff(&state.diff_bytes(&ghost.uuid));
        let body = encode(1 << 20, |out| {
            write_state_payload(out, &TaskId::EMPTY, diff.payload())
        })
        .unwrap();
        let reply = world.direct(oss_stock_coordination::actions::PUBLISH_STATE, &body);
        let rejection = reply.unwrap_err();
        assert_eq!(
            rejection.kind,
            RejectionKind::IncompatibleVersion,
            "seed {seed}"
        );
        assert_eq!(world.follower.applier().applied.len(), before);
        world.managers[0].update(world.now);
        world.run_until(world.now + 1_000);
        assert!(world.settled_on(0), "seed {seed}");
    }
}

#[test]
fn a_manager_failover_moves_the_follower_to_the_new_term() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        let wait = world.rng.below(2_000);
        world.run_until(world.now + wait);
        world.crash(0);
        // An election takes a moment; the new manager publishes term 2.
        let wait = 500 + world.rng.below(1_500);
        world.run_until(world.now + wait);
        let state = world.managers[0].state.clone();
        let now = world.now;
        world.managers[1].take_over(now, 2, state);
        world.run_until(world.now + 5_000);
        assert!(world.settled_on(1), "seed {seed}: {:?}", world.log);
        assert_eq!(world.follower.current_term(), 2);
        assert_eq!(world.applied().unwrap().manager.as_deref(), Some("m2-id"));
    }
}

#[test]
fn a_new_manager_not_publishing_to_the_follower_is_found_and_joined() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        world.crash(0);
        let mut state = world.managers[0].state.clone();
        // The new manager dropped the follower from its state.
        state.nodes.retain(|n| n.ephemeral_id != R1);
        let now = world.now;
        world.managers[1].take_over(now, 2, state);
        world.run_until(world.now + 10_000);
        assert!(world.settled_on(1), "seed {seed}: {:?}", world.log);
        assert_eq!(world.follower.current_term(), 2);
    }
}

#[test]
fn a_partition_removes_the_follower_and_healing_lets_it_rejoin() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        let cut = if seed % 2 == 0 {
            Cut::Disconnect
        } else {
            Cut::Blackhole
        };
        world.cut(0, cut);
        world.run_until(world.now + 60_000);
        assert!(
            !world.managers[0].has(R1),
            "seed {seed}: the manager removed the follower"
        );
        assert_eq!(world.follower.mode(), Some(Mode::Candidate), "seed {seed}");
        let removed_version = world.managers[0].state.version;
        world.heal(0);
        world.run_until(world.now + 10_000);
        assert!(
            world.settled_on(0),
            "seed {seed}: rejoined: {:?}",
            world.log
        );
        assert!(world.applied().unwrap().version > removed_version);
    }
}

#[test]
fn a_stale_term_or_version_publication_is_refused() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        let old = world.managers[0].state.clone();
        world.crash(0);
        let now = world.now;
        world.managers[1].take_over(now, 2, old.clone());
        world.run_until(world.now + 5_000);
        assert!(world.settled_on(1), "seed {seed}");
        let applied = world.applied().unwrap().clone();
        // The old manager comes back believing it still leads term 1.
        let mut stale = old;
        stale.version += 10;
        stale.uuid = "zombie".into();
        let reply = publish(&mut world, &stale);
        let rejection = reply.unwrap_err();
        assert_eq!(rejection.kind, RejectionKind::CoordinationState);
        assert_eq!(
            rejection.message,
            "incoming term 1 does not match current term 2"
        );
        // An old version of the current term is refused too.
        let mut replay = applied.clone();
        replay.uuid = "replayed".into();
        let rejection = publish(&mut world, &replay).unwrap_err();
        assert!(
            rejection.message.starts_with("incoming version"),
            "{}",
            rejection.message
        );
        assert_eq!(
            world.applied().unwrap(),
            &applied,
            "seed {seed}: nothing applied"
        );
        assert_eq!(world.follower.leader().unwrap().name, "m2");
        assert_eq!(world.follower.current_term(), 2);
    }
}

/// Sends `state` to the follower as a full publication and returns its
/// answer.
fn publish(
    world: &mut World,
    state: &toy::ToyState,
) -> Result<Vec<u8>, oss_stock_coordination::wire::Rejection> {
    let publication = Publication::full(&state.bytes());
    let body = encode(1 << 20, |out| {
        write_state_payload(out, &TaskId::EMPTY, publication.payload())
    })
    .unwrap();
    world.direct(oss_stock_coordination::actions::PUBLISH_STATE, &body)
}

/// The time from a silent cut until the follower gives up on its manager,
/// and until the manager removes the follower, against the settings.
fn detection(seed: u64, settings: CoordinationSettings) -> (u64, u64) {
    let mut world = joined(seed, settings);
    let wait = world.rng.below(3_000);
    world.run_until(world.now + wait);
    let cut_at = world.now;
    world.cut(0, Cut::Blackhole);
    world.run_until(cut_at + 400_000);
    let candidate_at = world
        .modes
        .iter()
        .find(|(at, mode)| *at >= cut_at && mode.starts_with("Candidate"))
        .expect("the follower failed its manager")
        .0;
    let removed_at = world.managers[0]
        .removed
        .iter()
        .find(|(eph, _, _)| eph == R1)
        .expect("removed")
        .1;
    (candidate_at - cut_at, removed_at - cut_at)
}

#[test]
fn fault_detection_follows_the_stock_settings() {
    let fast = CoordinationSettings::from_pairs([
        ("cluster.fault_detection.leader_check.interval", "500ms"),
        ("cluster.fault_detection.leader_check.timeout", "2s"),
        ("cluster.fault_detection.leader_check.retry_count", "2"),
        ("cluster.fault_detection.follower_check.interval", "300ms"),
        ("cluster.fault_detection.follower_check.timeout", "1s"),
        ("cluster.fault_detection.follower_check.retry_count", "4"),
    ])
    .unwrap();
    for config in [settings(), fast] {
        for seed in 0..SEEDS {
            let (leader_lost, follower_removed) = detection(seed, config);
            // A check started just before the cut fails too; the slack is
            // one round trip of simulated delay either side.
            let slack = 2 * 20;
            for (measured, check) in [
                (leader_lost, config.leader_check),
                (follower_removed, config.follower_check),
            ] {
                let retries = u64::from(check.retry_count);
                let least = retries * check.timeout + (retries - 1) * check.interval;
                let most = least + check.interval;
                assert!(
                    measured + slack >= least && measured <= most + slack,
                    "seed {seed}: {measured} ms outside [{least}, {most}] for {check:?}"
                );
            }
        }
    }
}

#[test]
fn a_dropped_connection_fails_the_manager_at_once() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        let at = world.now;
        world.cut(0, Cut::Disconnect);
        world.run_until(at);
        let candidate_at = world
            .modes
            .iter()
            .rev()
            .find(|(_, m)| m.starts_with("Candidate"))
            .unwrap()
            .0;
        assert_eq!(candidate_at, at, "seed {seed}");
    }
}

#[test]
fn a_state_the_follower_cannot_read_refuses_the_join_by_name() {
    for seed in 0..SEEDS {
        let mut world = World::new(seed, settings());
        world.managers[0].state.unknown_custom = Some("some_plugin_custom".into());
        world.follower.start(0);
        world.run_until(10_000);
        assert_eq!(world.follower.mode(), Some(Mode::Candidate), "seed {seed}");
        assert!(!world.managers[0].has(R1));
        let refusal = world.managers[0]
            .refused_joins
            .first()
            .expect("a refused join");
        assert!(refusal.contains("[some_plugin_custom]"), "{refusal}");
    }
}

#[test]
fn a_seed_replays_the_same_trace() {
    let run = |seed: u64| {
        let mut world = joined(seed, settings());
        for _ in 0..5 {
            let now = world.now;
            world.managers[0].update(now);
            world.run_until(now + 100);
        }
        world.crash(0);
        let state = world.managers[0].state.clone();
        let now = world.now;
        world.managers[1].take_over(now + 700, 2, state);
        world.run_until(world.now + 5_000);
        world.log
    };
    for seed in 0..4 {
        assert_eq!(run(seed), run(seed), "seed {seed}");
    }
    assert_ne!(run(1), run(2), "seeds change the delays");
}

#[test]
fn a_refused_check_fails_the_manager_at_the_next_check() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        let at = world.now;
        world.cut(0, Cut::Refuse);
        world.run_until(at + 5_000);
        let candidate_at = world
            .modes
            .iter()
            .rev()
            .find(|(_, m)| m.starts_with("Candidate"))
            .unwrap()
            .0;
        let interval = settings().leader_check.interval;
        assert!(
            candidate_at > at && candidate_at <= at + interval + 40,
            "seed {seed}: {candidate_at} after {at}"
        );
    }
}

/// A follower check from the manager, answered directly.
fn follower_check(
    world: &mut World,
    term: i64,
) -> Result<Vec<u8>, oss_stock_coordination::wire::Rejection> {
    let check = oss_stock_coordination::wire::FollowerCheckRequest {
        parent: TaskId::EMPTY,
        term,
        sender: world.managers[0].node.clone(),
    };
    let body = encode(1 << 20, |out| check.write(out)).unwrap();
    world.direct(oss_stock_coordination::actions::FOLLOWER_CHECK, &body)
}

#[test]
fn a_candidate_answers_follower_checks_only_while_rejoining() {
    for seed in 0..SEEDS {
        let mut world = joined(seed, settings());
        // The connection to the manager blips on the follower's side only.
        let manager = world.managers[0].node.clone();
        let now = world.now;
        world.follower.disconnected(now, &manager);
        assert_eq!(world.follower.mode(), Some(Mode::Candidate));
        assert!(!world.follower.join_pending());
        let faulty = follower_check(&mut world, 1).unwrap_err();
        assert!(
            faulty
                .message
                .contains("received check from faulty cluster-manager"),
            "{}",
            faulty.message
        );
        let stale = follower_check(&mut world, 0).unwrap_err();
        assert!(
            stale.message.contains("current term is [1]"),
            "{}",
            stale.message
        );
        // Once its join is on the way, the check is answered.
        for _ in 0..2_000 {
            if world.follower.join_pending() {
                break;
            }
            let next = world.now + 1;
            world.run_until(next);
        }
        assert!(world.follower.join_pending(), "seed {seed}");
        follower_check(&mut world, 1).expect("answered while rejoining");
        world.run_until(world.now + 5_000);
        assert!(world.settled_on(0), "seed {seed}");
    }
}
