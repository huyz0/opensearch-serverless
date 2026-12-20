//! Snapshots written on the node's pool: an export and a stop wait for the
//! write in flight, and how long a write waits while its group snapshots
//! large registers, the driver writing the file against a pool of one or two writers (a
//! measurement, run by hand; provisional).

use super::*;

#[test]
#[ignore = "measurement, run by hand"]
fn swap_latency_through_snapshots_of_large_registers() {
    // Shared: one pool for all three voters, as on a node holding many
    // groups' replicas; own: a pool each, as with each voter its own node.
    for (writers, own) in [(0, false), (1, true), (2, true), (1, false), (2, false)] {
        let pool = (writers > 0 && !own).then(|| SnapshotPool::start(writers).expect("writers"));
        let cluster = group_own(
            &format!("costs-stall-{writers}-{own}"),
            Settings::default(),
            (pool, if own { writers } else { 0 }),
        );
        let store = cluster.client();
        // ALLOC: one value of a test size.
        let value = vec![7_u8; MANIFEST];
        std::thread::scope(|s| {
            for w in 0..16 {
                let (store, value) = (&store, &value);
                s.spawn(move || {
                    for i in (w..HELD / 2).step_by(16) {
                        let _ = store.create(&format!("held/{i:06}"), value);
                    }
                });
            }
        });
        let before = cluster.status(0).expect("voter 0").snapshot;
        // 16 writers swap their own register; a failed call counts and the
        // writer reads its generation back.
        let failed = AtomicU64::new(0);
        let mut sorted: Vec<Duration> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|w| {
                    let (store, value, failed) = (&store, &value, &failed);
                    s.spawn(move || {
                        let key = format!("swapped/{w}");
                        let _ = store.create(&key, value);
                        let mut generation = store.generation(&key).unwrap_or(0);
                        // ALLOC: one duration a write, a few thousand.
                        let mut times = Vec::with_capacity(1_500);
                        for _ in 0..1_500 {
                            let at = Instant::now();
                            match store.swap(&key, generation, value) {
                                Ok(SwapOutcome::Applied(g)) => generation = g,
                                _ => {
                                    failed.fetch_add(1, Ordering::Relaxed);
                                    generation = store.generation(&key).unwrap_or(generation);
                                }
                            }
                            times.push(at.elapsed());
                        }
                        times
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("writer"))
                .collect()
        });
        sorted.sort_unstable();
        let after = cluster.status(0).expect("voter 0").snapshot;
        let at = |q: usize| sorted[(sorted.len() - 1) * q / 100];
        println!(
            "snapshot writers {writers} (own pools {own}): 80 MiB of registers, {} swaps ({} failed), voter 0 snapshot {before} -> {after}; p50 {:?} p99 {:?} max {:?}",
            sorted.len(),
            failed.load(Ordering::Relaxed),
            at(50),
            at(99),
            at(100),
        );
    }
}

// A group whose snapshots fall due every few entries, every one handed to
// a pool of one writer that the returned sender holds busy.
fn held_pool(tag: &str) -> (Cluster, std::sync::mpsc::SyncSender<()>) {
    let pool = SnapshotPool::start(1).expect("writer");
    let held = pool.hold();
    let settings = Settings {
        snapshot_every: 8,
        inline_below: 0,
        ..Settings::default()
    };
    let cluster = group_on(tag, settings, Some(pool));
    let store = cluster.client();
    for i in 0..20 {
        store.create(&format!("k{i:02}"), b"v").expect("create");
    }
    (cluster, held)
}

#[test]
fn an_export_waits_for_the_snapshot_the_pool_is_writing() {
    let (cluster, held) = held_pool("pool-export");
    let l = cluster.leader().expect("a leader");
    let applied = cluster.status(l).expect("status").applied;
    let service = cluster.members[l].slot.get().expect("service");
    let export = std::thread::spawn(move || service.export(Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!export.is_finished(), "answered before the write");
    drop(held);
    let export = export.join().expect("export").expect("exports");
    assert!(
        export.meta.index >= applied,
        "{} < {applied}",
        export.meta.index
    );
}

#[test]
fn a_stop_waits_for_the_snapshot_the_pool_is_writing() {
    let (cluster, held) = held_pool("pool-stop");
    let service = cluster.members[0].slot.get().expect("service");
    let stop = std::thread::spawn(move || service.stop());
    std::thread::sleep(Duration::from_millis(300));
    assert!(!stop.is_finished(), "let go of the directory mid-write");
    drop(held);
    stop.join().expect("stop");
}
