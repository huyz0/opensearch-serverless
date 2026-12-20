//! What a split by write rate buys (docs/specs/metadata-on-state AC-42, the
//! default of `serverless.state.split.write_rate`): 64 writers swap 256
//! registers of one range over the real transport with a 1 ms hop between
//! nodes, with the splitters' write rate off and at a few thresholds, and
//! the test prints the swaps a second before and after the range split and
//! when it split. Three voters in one process; a measurement, run by hand;
//! provisional.

use std::sync::atomic::AtomicBool;

use oss_state::ranges::RangeStore;

use super::super::split::{retry, started};
use super::*;

fn splitters(cluster: &Cluster, write_rate: u64) -> Vec<super::super::super::Splitter> {
    use super::super::super::{NodeGroups, SplitSettings, Splitter};
    (0..3)
        .map(|i| {
            let groups = NodeGroups::new(
                cluster.names.clone(),
                link(
                    &cluster.addresses,
                    &identity(&node_name(i), &format!("e{i}")),
                ),
                ClientSettings {
                    deadline: Duration::from_secs(20),
                    attempt: Duration::from_secs(10),
                    ..ClientSettings::default()
                },
            );
            Splitter::start(
                Arc::clone(&cluster.members[i].groups),
                RangeStore::new(groups),
                SplitSettings {
                    enabled: true,
                    percent: 90,
                    check: Duration::from_millis(1_000),
                    cooldown: Duration::from_secs(600),
                    max_groups: 8,
                    write_rate,
                },
            )
            .expect("splitter")
        })
        .collect()
}

#[test]
#[ignore = "measurement, run by hand"]
fn swaps_a_second_before_and_after_a_split_by_write_rate() {
    const KEYS: usize = 256;
    const WRITERS: usize = 64;
    const SECONDS: u64 = 30;
    for rate in [0_u64, 600, 800, 1_000] {
        let cluster = Cluster::with_cap(&format!("gain-{rate}"), settings(), 64 << 20);
        cluster.wait("a leader", |c| c.leader().is_some());
        let store = started(&cluster);
        retry("bootstrap", || store.bootstrap(GROUP).ok());
        let keys: Vec<String> = (0..KEYS).map(|i| format!("k/{i:03}")).collect();
        for k in &keys {
            retry("a write", || store.create(k, b"0").ok());
        }
        let running = splitters(&cluster, rate);
        let _hop = Hop::set(1_000);
        let done = AtomicU64::new(0);
        let stop = AtomicBool::new(false);
        // Swaps done by the end of each second.
        let mut by_second: Vec<u64> = Vec::new();
        let mut split_at = None;
        std::thread::scope(|s| {
            for w in 0..WRITERS {
                let (store, keys, done, stop) = (&store, &keys, &done, &stop);
                s.spawn(move || {
                    let mut i = w;
                    while !stop.load(Ordering::Relaxed) {
                        let key = &keys[i % KEYS];
                        let mut buf = [0u8; 16];
                        if let Ok(Some(read)) = store.read(key, &mut buf)
                            && let Ok(SwapOutcome::Applied(_)) =
                                store.swap(key, read.generation, b"1")
                        {
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                        i += WRITERS;
                    }
                });
            }
            for second in 0..SECONDS {
                std::thread::sleep(Duration::from_secs(1));
                by_second.push(done.load(Ordering::Relaxed));
                if split_at.is_none() && cluster.members[0].groups.ids().len() > 2 {
                    split_at = Some(second + 1);
                }
            }
            stop.store(true, Ordering::Relaxed);
        });
        let rate_over = |from: usize, to: usize| {
            (by_second[to - 1] - by_second[from - 1]) as f64 / (to - from) as f64
        };
        println!(
            "write_rate {rate}: split after {split_at:?} s; swaps a second, seconds 2-6 {:.0}, \
             last 10 {:.0}",
            rate_over(2, 6),
            rate_over(SECONDS as usize - 10, SECONDS as usize),
        );
        for s in &running {
            s.stop();
        }
    }
}
