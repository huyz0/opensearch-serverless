//! What one slice of the orphan walk over registers held on a state group
//! costs (docs/specs/metadata-on-state AC-41, the default of
//! `serverless.janitor.orphan_register_slice_budget`): a group of three
//! voters holds the commit registers and heads of live index incarnations
//! and of gone ones, and the walk runs slices of each budget to the end of
//! its cycle, printing each slice's wall time, the process CPU and the group
//! calls it made. A measurement, run by hand; provisional.

use std::sync::Arc;

use oss_blob::state::{MeteredState, StateCounts, StateOp, StateStore};
use oss_cluster::heads::shard_head_key;
use oss_format::{IndexRecord, ShardHead};
use oss_janitor::JanitorError;
use oss_janitor::orphans::{Config, GroupSweeper, IndexPins, PinSource};
use oss_meta::{DeleteMode, DescriptorStore};

use super::*;

const BASE: &str = "d/";

/// No point in time or snapshot pins anything.
struct NoPins;

impl PinSource for NoPins {
    fn collect(&self, _: &mut IndexPins) -> Result<(), JanitorError> {
        Ok(())
    }
}

fn uuid(i: usize) -> String {
    format!("U{i:021}")
}

/// Shard 0's commit register and head of `index` at `uuid`, its head owned
/// by no one.
fn shard(state: &dyn StateStore, index: &str, uuid: &str) {
    let name = format!("{index}#{uuid}#0");
    let _ = state.create(&format!("{BASE}segments/{name}/manifest"), &[7; 600]);
    let head = ShardHead {
        index: index.to_owned(),
        shard: 0,
        term: 1,
        owner_node_id: None,
        owner_ephemeral_id: None,
        lease_expires_at_millis: 0,
        index_uuid: Some(uuid.to_owned()),
        writers: vec!["n1".to_owned()],
    };
    let mut buf = vec![0u8; 4096];
    let len = head.write(&mut buf).expect("head");
    let _ = state.create(&shard_head_key(BASE, index, 0), &buf[..len]);
}

const LIVE: usize = 1_000;
const GONE: usize = 1_000;

/// A group holding `LIVE` live and `GONE` gone shards' registers, the
/// counts of its calls and the descriptors over it.
fn filled(
    tag: &str,
) -> (
    Cluster,
    Arc<StateCounts>,
    Arc<dyn StateStore>,
    DescriptorStore,
) {
    let cluster = group(tag);
    let counts = Arc::new(StateCounts::new("group"));
    let state: Arc<dyn StateStore> = Arc::new(MeteredState::new(
        Arc::new(cluster.client()),
        Arc::clone(&counts),
    ));
    let bucket = Arc::new(oss_blob::emulator::Emulator::new(1 << 30, 3));
    let descriptors = DescriptorStore::new(bucket, BASE, DeleteMode::Conditional)
        .expect("descriptors")
        .with_state(Arc::clone(&state));
    std::thread::scope(|s| {
        for w in 0..16 {
            let (state, descriptors) = (&state, &descriptors);
            s.spawn(move || {
                let mut buf = vec![0u8; 1 << 16];
                for i in (w..LIVE + GONE).step_by(16) {
                    let (index, id) = if i < LIVE {
                        (format!("live{i:05}"), uuid(i))
                    } else {
                        (format!("gone{i:05}"), uuid(i))
                    };
                    if i < LIVE {
                        descriptors
                            .create(&IndexRecord::new(&index, &id, 1), 1, &mut buf)
                            .expect("descriptor");
                    }
                    shard(state.as_ref(), &index, &id);
                }
            });
        }
    });
    (cluster, counts, state, descriptors)
}

const CONFIG: Config = Config {
    dry_run: true,
    max_pins: 100_000,
    descriptor_bytes: 1 << 16,
};

#[test]
#[ignore = "measurement, run by hand"]
fn orphan_walk_slices_on_a_group() {
    let (_cluster, counts, state, descriptors) = filled("costs-orphans");
    let config = CONFIG;
    let now = i64::try_from(oss_cluster::placement::now_millis()).expect("now");
    for budget in [100, 200, 1_000] {
        let sweeper = GroupSweeper::new(
            (state.as_ref(), &descriptors),
            BASE,
            config,
            (&NoPins, &NoPins),
            0,
        );
        let mut slices = 0;
        let mut seen = 0;
        let mut worst = Duration::ZERO;
        let mut total = Duration::ZERO;
        let cpu = cpu_secs();
        let calls: Vec<u64> = StateOp::ALL.iter().map(|op| counts.count(*op)).collect();
        loop {
            let started = Instant::now();
            let done = sweeper.slice(budget, now).expect("slice");
            let took = started.elapsed();
            worst = worst.max(took);
            total += took;
            slices += 1;
            seen += done.keys;
            if done.cycle_ended {
                break;
            }
        }
        let cpu = cpu_secs() - cpu;
        let made: Vec<String> = StateOp::ALL
            .iter()
            .zip(&calls)
            .map(|(op, before)| format!("{op:?} {}", counts.count(*op) - before))
            .collect();
        println!(
            "budget {budget}: {slices} slices over {seen} keys, a slice {:.1} ms mean, \
             {:.1} ms worst, CPU {:.2} ms a slice (client and three voters), calls [{}]",
            total.as_secs_f64() * 1e3 / slices as f64,
            worst.as_secs_f64() * 1e3,
            cpu * 1e3 / slices as f64,
            made.join(", ")
        );
        // Dry run: the next budget walks the same keys from the start.
        let mut buf = [0u8; 1024];
        if let Some(read) = state
            .read(&format!("{BASE}gc/orphan-register-cursor"), &mut buf)
            .expect("cursor")
        {
            let _ = state.delete(&format!("{BASE}gc/orphan-register-cursor"), read.generation);
        }
    }
}

/// Swaps of 8 writers on their own registers while slices of each budget
/// run back to back, against none before and after (the gate on the
/// budget's default: write p99 within 5%).
#[test]
#[ignore = "measurement, run by hand"]
fn writes_during_orphan_walk_slices() {
    let (cluster, _counts, state, descriptors) = filled("costs-orphan-writes");
    let store = cluster.client();
    // A hop between zones keeps the calls under the rig's replay cache
    // (100,000 nonces a window), which writes with no hop fill in 15 s.
    let _hop = Hop::set(1_000);
    let now = i64::try_from(oss_cluster::placement::now_millis()).expect("now");
    for budget in [0, 200, 1_000, 0] {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (mut slices, mut failed, mut last) = (0, 0, String::new());
        let mut times: Vec<Duration> = std::thread::scope(|s| {
            let writers: Vec<_> = (0..8)
                .map(|w| {
                    let (store, stop) = (&store, &stop);
                    s.spawn(move || {
                        let key = format!("swapped/{budget}/{w}");
                        let value = [7_u8; 600];
                        let _ = store.create(&key, &value);
                        let mut generation = store.generation(&key).unwrap_or(0);
                        // ALLOC: one duration a write, a few thousand.
                        let mut times = Vec::with_capacity(4_096);
                        while !stop.load(Ordering::Relaxed) {
                            let at = Instant::now();
                            if let Ok(SwapOutcome::Applied(g)) =
                                store.swap(&key, generation, &value)
                            {
                                generation = g;
                                times.push(at.elapsed());
                            } else {
                                // A refused call is not timed; the writer
                                // backs off and reads its generation back.
                                std::thread::sleep(Duration::from_millis(10));
                                generation = store.generation(&key).unwrap_or(generation);
                            }
                        }
                        times
                    })
                })
                .collect();
            let sweeper = GroupSweeper::new(
                (state.as_ref(), &descriptors),
                BASE,
                CONFIG,
                (&NoPins, &NoPins),
                0,
            );
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until {
                if budget == 0 {
                    std::thread::sleep(Duration::from_millis(50));
                } else {
                    match sweeper.slice(budget, now) {
                        Ok(_) => slices += 1,
                        Err(e) => {
                            failed += 1;
                            last = format!("{e:?}");
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
            }
            stop.store(true, Ordering::Relaxed);
            writers
                .into_iter()
                .flat_map(|h| h.join().expect("writer"))
                .collect()
        });
        times.sort_unstable();
        let at = |q: usize| times[(times.len() - 1) * q / 100];
        println!(
            "budget {budget}: {slices} slices in 10 s ({failed} failed, last {last}), {} swaps, \
             p50 {:?} p99 {:?} max {:?}",
            times.len(),
            at(50),
            at(99),
            at(100),
        );
    }
}
