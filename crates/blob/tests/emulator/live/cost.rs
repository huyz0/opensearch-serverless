//! Whole-cycle budgets include collection and data-plane checks.
use super::*;

fn counts(e: &dyn BlobStore) -> [u64; 4] {
    let m = e.meter();
    [
        m.count(S3Op::Get)
            .checked_add(m.count(S3Op::GetRange))
            .unwrap(),
        m.count(S3Op::Head),
        m.count(S3Op::Put),
        m.count(S3Op::List),
    ]
}

fn delta(e: &dyn BlobStore, old: [u64; 4]) -> [u64; 4] {
    let now = counts(e);
    std::array::from_fn(|i| now[i].checked_sub(old[i]).unwrap())
}

pub(super) fn publication_p99(s: &dyn BlobStore, k: &str) -> u128 {
    let mut g = create(s, k, b"start");
    let before = s.meter().total();
    let mut times = [0u128; 256];
    for t in &mut times {
        let now = std::time::Instant::now();
        let SwapOutcome::Applied(next) = s.swap_register(k, g, b"commit").unwrap() else {
            panic!()
        };
        *t = now.elapsed().as_nanos();
        g = next;
    }
    assert_eq!(s.meter().total().saturating_sub(before), 256);
    times.sort_unstable();
    times[253]
}

pub(super) fn exercise_cycle(e: &dyn BlobStore, source: &LiveStore, key: &str) {
    let start = counts(e);
    let mut g = create(source, key, b"0");
    for i in 1..8 {
        let SwapOutcome::Applied(next) = source.swap_register(key, g, &[i]).unwrap() else {
            panic!()
        };
        g = next;
    }
    assert_eq!(delta(e, start), [0, 0, 8, 0]);
    let read_start = counts(e);
    assert_eq!(read(source, key), [7]);
    assert_eq!(delta(e, read_start), [1, 1, 0, 0]);
    let gc = counts(e);
    assert!(source.take_dirty());
    assert_eq!(source.collect_observed().unwrap(), (8, 7));
    assert_eq!(delta(e, gc), [1, 0, 9, 0]);
    assert!(!source.take_dirty());
    let access = source.access();
    access
        .set("dev", "logs", "sam", Some(false), std::time::Duration::ZERO)
        .unwrap();
    let held = access.enter("dev", "logs", "sam", false).unwrap();
    assert!(access.accepting().unwrap());
    drop(held);
    assert_eq!(delta(e, start), [6, 1, 20, 0]);
}

#[test]
fn a_deferred_mount_preserves_the_cut_during_remote_publication_and_collection() {
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/indices/logs";
    let g = create(&source, key, b"before");
    source.fork("dev", None, |_| panic!()).unwrap();
    let start = counts(&*e);
    let view = LiveStore::open_view(e.clone(), "main/").unwrap();
    let child = view.mount("dev").unwrap();
    assert_eq!(delta(&*e, start), [2, 0, 0, 0]);
    source.swap_register(key, g, b"after").unwrap();
    assert_eq!(source.collect_observed().unwrap(), (2, 0));
    assert_eq!(read(&child, "indices/logs"), b"before");
    assert_eq!(read(&view, key), b"after");
    drop(child);
    source.retire("dev").unwrap();
    assert!(view.mount("dev").is_err());
    assert_eq!(source.collect().unwrap(), (1, 1));
    assert_eq!(read(&view, key), b"after");
}

#[test]
fn an_abandoned_remote_suffix_is_found_by_manual_gc_restart_or_periodic_discovery() {
    for mode in 0..3 {
        let e = Arc::new(emulator());
        LiveStore::initialize_logical(&*e, "main/").unwrap();
        let source = LiveStore::open(e.clone(), "main/").unwrap();
        let peer = LiveStore::open(e.clone(), "main/").unwrap();
        let key = "main/indices/logs";
        let g = create(&peer, key, b"first");
        peer.swap_register(key, g, b"last").unwrap();
        drop(peer);
        let start = counts(&*e);
        assert_eq!(source.collect_observed().unwrap(), (0, 0));
        assert_eq!(delta(&*e, start), [1, 0, 0, 0]);
        let result = match mode {
            0 => source.collect(),
            1 => {
                let restarted = LiveStore::open(e.clone(), "main/").unwrap();
                assert!(restarted.take_dirty());
                restarted.collect_observed()
            }
            _ => {
                for _ in 1..127 {
                    assert_eq!(source.collect_observed().unwrap(), (0, 0));
                }
                source.collect_observed()
            }
        };
        assert_eq!(result.unwrap(), (2, 1));
        assert_eq!(read(&source, key), b"last");
    }
}

#[test]
fn a_remote_pin_survives_in_flight_background_compaction() {
    use oss_blob::emulator::hold::Release;
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let peer = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/indices/logs";
    let g = create(&source, key, b"old");
    source.swap_register(key, g, b"new").unwrap();
    let gates = e.hold_next(S3Op::Put, 2);
    std::thread::scope(|scope| {
        let gc = scope.spawn(|| source.collect_observed());
        for (i, gate) in gates.iter().enumerate() {
            assert!(gate.wait_arrived(std::time::Duration::from_secs(5)));
            if i == 1 {
                peer.fork("dev", None, |_| panic!()).unwrap();
            }
            gate.release(Release::Land);
        }
        assert_eq!(gc.join().unwrap(), Err(BlobError::Conflict));
    });
    assert_eq!(source.collect_observed().unwrap(), (2, 0));
    let child = peer.mount("dev").unwrap();
    assert_eq!(read(&child, "indices/logs"), b"new");
}

#[test]
fn cached_source_metadata_still_checks_for_remote_changes() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let remote = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/indices/logs";
    let g = create(&remote, key, b"first");
    let budget = MemoryBudget::new(
        &BudgetConfig::new(8 << 20)
            .with_pool(Pool::PageCache, 8 << 20)
            .unwrap(),
    );
    source.cache_metadata(&budget);
    assert_eq!(read(&source, key), b"first");
    let start = counts(&*e);
    assert_eq!(read(&source, key), b"first");
    assert_eq!(delta(&*e, start), [0, 1, 0, 0]);
    let SwapOutcome::Applied(next) = remote.swap_register(key, g, b"second").unwrap() else {
        panic!()
    };
    assert_eq!(read(&source, key), b"second");
    assert_eq!(read(&source, key), b"second");
    remote.delete_register(key, next).unwrap();
    assert!(source.head(key).unwrap().is_none());
    let manifest = "main/segments/logs#u#0/manifest";
    let start = counts(&*e);
    create(&source, manifest, b"fresh");
    assert_eq!(read(&source, manifest), b"fresh");
    assert_eq!(delta(&*e, start), [0, 1, 1, 0]);
    drop(budget);
}

#[test]
fn global_peer_sample_bounds_a_skewed_group_with_verified_heads() {
    use oss_blob::branch::live::{CutStep, Partitions};
    let e = Arc::new(Emulator::new(128 << 20, 1));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let peer = LiveStore::open(e.clone(), "main/").unwrap();
    for shard in 0..4096 {
        let lane = Partitions::Wide.partition("logs", shard);
        if lane >= 128 {
            continue;
        }
        let key = format!("main/segments/logs#u#{shard}/manifest");
        let mut g = create(&peer, &key, b"0");
        if lane != 0 {
            for i in 1..9 {
                let SwapOutcome::Applied(next) = peer.swap_register(&key, g, &[i]).unwrap() else {
                    panic!()
                };
                g = next;
            }
        }
    }
    let start = counts(&*e);
    source
        .fork_global(
            "cut",
            None,
            |_| panic!(),
            |step, id, reply| {
                match step {
                    CutStep::Arm => reply(&peer.arm_cut(id, Arc::new(|| Some(false)))?),
                    CutStep::Flip => {}
                    CutStep::Report => reply(&peer.cut_report(id)?),
                    CutStep::Finish => peer.finish_cut(id),
                }
                Ok(())
            },
        )
        .unwrap();
    let [_, heads, _, lists] = delta(&*e, start);
    assert_eq!((heads, lists), (2, 32));
    let unknown = LiveStore::open(e.clone(), "main/").unwrap();
    let quiet = (0..4096)
        .find(|&s| Partitions::Wide.partition("logs", s) == 0)
        .unwrap();
    let key = format!("main/segments/logs#u#{quiet}/manifest");
    let g = unknown
        .read_register(&key, &mut [0; 32])
        .unwrap()
        .unwrap()
        .generation;
    assert_eq!(
        source.fork_global(
            "incomplete",
            None,
            |_| panic!(),
            |step, id, reply| {
                match step {
                    CutStep::Arm => reply(&peer.arm_cut(id, Arc::new(|| Some(false)))?),
                    CutStep::Flip => {
                        assert!(matches!(
                            unknown.swap_register(&key, g, b"hidden")?,
                            SwapOutcome::Applied(_)
                        ));
                    }
                    CutStep::Report => reply(&peer.cut_report(id)?),
                    CutStep::Finish => peer.finish_cut(id),
                }
                Ok(())
            }
        ),
        Err(BlobError::Conflict)
    );
    assert!(source.mount("incomplete").is_err());
}

#[test]
fn recent_pack_ranges_use_one_request_and_observe_remote_deletion() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::PageCache, 64 << 20)
            .unwrap(),
    );
    source.cache_metadata(&budget);
    let key = "main/packs/source/e=00000000000000000123/00000000000000000000";
    let mut bytes = [42; 12000];
    bytes[9000] = 11;
    let start = counts(&*e);
    put(&source, key, &bytes);
    let range = ByteRange::From {
        start: 9000,
        len: 9000,
    };
    assert_eq!(get_all(&source, key, range).unwrap(), bytes[9000..]);
    assert_eq!(delta(&*e, start), [0, 1, 1, 0]);
    let peer = LiveStore::open(e.clone(), "main/").unwrap();
    peer.delete(key).unwrap();
    assert_eq!(get_all(&source, key, range), Err(BlobError::NotFound));
    put(&peer, key, b"new");
    assert_eq!(get_all(&source, key, ByteRange::Full).unwrap(), b"new");
}

#[test]
fn small_receipts_survive_pins_restart_and_stale_creates() {
    let e = Arc::new(emulator());
    LiveStore::initialize_retained(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let stale = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/segments/logs#u#0/manifest";
    let start = counts(&*e);
    let mut g = create(&source, key, b"first");
    for i in 1..8 {
        let SwapOutcome::Applied(next) = source.swap_register(key, g, &[i]).unwrap() else {
            panic!()
        };
        g = next;
    }
    assert_eq!(delta(&*e, start), [0, 0, 8, 0]);
    let start = counts(&*e);
    assert_eq!(source.collect_observed().unwrap(), (8, 0));
    assert_eq!(delta(&*e, start), [1, 0, 1, 0]);
    assert!(matches!(
        stale.create_register(key, b"stale").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    let descriptor = create(&source, "main/indices/logs", b"descriptor");
    source.fork("scoped", Some("logs"), |_| Ok(())).unwrap();
    let SwapOutcome::Applied(g) = source.swap_register(key, g, &[77; 5000]).unwrap() else {
        panic!()
    };
    source.swap_register(key, g, b"latest").unwrap();
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    assert_eq!(cold.collect().unwrap(), (3, 1));
    let child = cold.mount("scoped").unwrap();
    assert_eq!(read(&child, "segments/logs#u#0/manifest"), [7]);
    drop(child);
    cold.retire("scoped").unwrap();
    assert_eq!(cold.collect().unwrap().1, 0);
    assert_eq!(read(&cold, key), b"latest");
    assert!(matches!(
        cold.swap_register("main/indices/logs", descriptor, b"changed")
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(cold.collect().unwrap().1, 1);
}

#[test]
fn a_reader_reuses_pack_bytes_from_the_journal_header_get() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/packs/source/e=00000000000000000001/00000000000000000003";
    put(&source, key, &[9; 12000]);
    let reader = LiveStore::open(e.clone(), "main/").unwrap();
    reader.cache_metadata(&MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::PageCache, 64 << 20)
            .unwrap(),
    ));
    let start = counts(&*e);
    let get = || {
        get_all(
            &reader,
            key,
            ByteRange::From {
                start: 1000,
                len: 3010,
            },
        )
    };
    assert_eq!(get().unwrap(), [9; 3010]);
    assert_eq!(get().unwrap(), [9; 3010]);
    assert_eq!(delta(&*e, start), [1, 2, 0, 0]);
    assert_eq!(
        get_all(
            &reader,
            key,
            ByteRange::From {
                start: 12000,
                len: 2
            }
        ),
        Err(BlobError::InvalidRange)
    );
    // Replace a colliding slot while its earlier buffer is still streaming.
    let other = "main/packs/source/e=00000000000000000001/00000000000000000067";
    let mut seen = 0usize;
    reader
        .get(
            key,
            ByteRange::Full,
            &mut [0; 900],
            &mut |chunk: &[u8]| {
                if seen == 0 {
                    put(&reader, other, &[3; 12000]);
                }
                assert!(chunk.iter().all(|&n| n == 9));
                seen = seen.checked_add(chunk.len()).unwrap();
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(seen, 12000);
    assert_eq!(
        get_all(&reader, other, ByteRange::Full).unwrap(),
        [3; 12000]
    );
}

#[test]
fn a_hot_descriptor_stays_warm_across_busy_manifest_publications() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    source.cache_metadata(&MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::PageCache, 16 << 20)
            .unwrap(),
    ));
    let key = "main/indices/logs";
    create(&source, key, b"descriptor");
    let manifest = "main/segments/logs#u#0/manifest";
    for _ in 0..64 {
        put(&source, manifest, b"commit");
        assert_eq!(read(&source, key), b"descriptor");
    }
    let start = counts(&*e);
    for _ in 0..16 {
        put(&source, manifest, b"commit");
        assert_eq!(read(&source, key), b"descriptor");
    }
    assert_eq!(delta(&*e, start), [0, 16, 16, 0]);
}

#[test]
fn retained_layout_cold_gc_keeps_only_eligible_registers() {
    let e = Arc::new(emulator());
    LiveStore::initialize_retained(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    for key in [
        "main/shards/00-logs#0",
        "main/packs/source/ledger",
        "main/indices/logs",
        "main/segments/logs#u#0/manifest",
    ] {
        let g = create(&source, key, b"first");
        source.swap_register(key, g, b"next").unwrap();
    }
    let pack = "main/packs/source/e=00000000000000000001/00000000000000000003";
    put(&source, pack, b"small data");
    source.delete(pack).unwrap();
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    let start = counts(&*e);
    assert_eq!(cold.collect_observed().unwrap(), (10, 2));
    assert_eq!(delta(&*e, start)[2], 4);
    assert_eq!(read(&cold, "main/packs/source/ledger"), b"next");
    assert_eq!(
        get_all(&cold, pack, ByteRange::Full),
        Err(BlobError::NotFound)
    );
}
