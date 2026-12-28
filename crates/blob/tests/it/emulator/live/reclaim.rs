//! Reclamation costs, restart and publication fencing.
use super::*;

#[test]
fn a_background_batch_advances_two_thousand_publications_once() {
    let e = Arc::new(Emulator::new(128 << 20, 1));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let before = e.meter().total();
    for shard in 0..2049 {
        create(
            &source,
            &format!("main/segments/logs#u#{shard}/manifest"),
            b"a",
        );
    }
    assert_eq!(e.meter().total() - before, 2049);
    let start = e.meter().total();
    assert!(source.take_dirty());
    assert_eq!(source.collect_observed().unwrap(), (2048, 0));
    assert_eq!(e.meter().total() - start, 2);
    assert!(source.take_dirty());
    assert_eq!(source.collect_observed().unwrap(), (1, 0));
    assert!(!source.take_dirty());
}

#[test]
fn a_fully_pinned_pass_only_saves_the_cursor() {
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let k = "main/indices/logs";
    let g = create(&source, k, b"old");
    source.fork("keep", None, |_| panic!()).unwrap();
    source.swap_register(k, g, b"new").unwrap();
    let start = e.meter().total();
    assert_eq!(source.collect_observed().unwrap(), (2, 0));
    assert_eq!(e.meter().total() - start, 2);
    assert_eq!(read(&source.mount("keep").unwrap(), "indices/logs"), b"old");
}

const KEY: &str = "main/segments/logs#u#0/manifest";

fn retained() -> (Arc<Emulator>, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize_retained(&*e, "main/").unwrap();
    let writer = LiveStore::open(e.clone(), "main/").unwrap();
    let g = create(&writer, KEY, b"first");
    assert!(matches!(
        writer.swap_register(KEY, g, b"second"),
        Ok(SwapOutcome::Applied(_))
    ));
    assert_eq!(writer.collect_observed().unwrap(), (2, 0));
    (e, writer)
}

#[test]
fn reclamation_is_durable_after_a_lost_ack_and_never_reopens_a_slot() {
    use oss_blob::emulator::hold::Release;
    for failure in 0..4 {
        let (e, writer) = retained();
        let hold = e.hold_next(S3Op::Put, failure + 1);
        std::thread::scope(|scope| {
            let run = scope.spawn(|| writer.reclaim_metadata());
            for (i, h) in hold.iter().enumerate() {
                assert!(h.wait_arrived(std::time::Duration::from_secs(5)));
                h.release(if i == failure as usize {
                    Release::LandThenFail
                } else {
                    Release::Land
                });
            }
            assert!(run.join().unwrap().is_err());
        });
        let cold = LiveStore::open(e.clone(), "main/").unwrap();
        let n = match failure {
            0 | 1 => (2, 1),
            2 => (2, 0),
            _ => (0, 0),
        };
        assert_eq!(cold.collect_observed().unwrap(), n);
        let before = e.meter().count(S3Op::Put);
        assert_eq!(cold.reclaim_metadata().unwrap(), (0, 0));
        assert_eq!(e.meter().count(S3Op::Put), before);
        assert_eq!(read(&cold, KEY), b"second");
        let g = cold
            .read_register(KEY, &mut [0; 32])
            .unwrap()
            .unwrap()
            .generation;
        let start = e.meter().total();
        assert!(matches!(
            cold.swap_register(KEY, g, b"third"),
            Ok(SwapOutcome::Applied(_))
        ));
        assert_eq!(e.meter().total() - start, 1);
        assert_eq!(cold.collect_observed().unwrap(), (1, 1));
    }
}

#[test]
fn conversion_protects_scoped_and_global_pins_until_retirement() {
    let (e, writer) = retained();
    create(&writer, "main/indices/logs", b"descriptor");
    writer.fork("index", Some("logs"), |_| Ok(())).unwrap();
    writer.fork("all", None, |_| panic!()).unwrap();
    let g = writer
        .read_register(KEY, &mut [0; 32])
        .unwrap()
        .unwrap()
        .generation;
    writer.swap_register(KEY, g, b"latest").unwrap();
    assert_eq!(writer.collect_observed().unwrap(), (2, 0));
    let admin = LiveStore::open_view(e.clone(), "main/").unwrap();
    let lists = e.meter().count(S3Op::List);
    assert_eq!(admin.reclaim_metadata().unwrap(), (4, 1));
    assert_eq!(e.meter().count(S3Op::List) - lists, 32);
    for name in ["all", "index"] {
        let child = admin.mount(name).unwrap();
        assert_eq!(read(&child, &KEY[5..]), b"second");
        drop(child);
        admin.retire(name).unwrap();
        assert_eq!(admin.collect().unwrap().1, usize::from(name == "index"));
    }
    assert_eq!(read(&writer, KEY), b"latest");
}

#[test]
fn failed_discovery_does_not_change_the_layout() {
    let (e, writer) = retained();
    e.fail_next(S3Op::List, 1);
    let n = e.meter().count(S3Op::Put);
    assert!(writer.reclaim_metadata().is_err());
    assert_eq!(e.meter().count(S3Op::Put), n);
    assert_eq!(writer.reclaim_metadata().unwrap(), (2, 1));
    assert!(catalog().1.reclaim_metadata().is_err());
}

#[test]
fn cold_sweep_reads_a_hot_history_once_per_slot() {
    let e = Arc::new(Emulator::new(128 << 20, 1));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let writer = LiveStore::open(e.clone(), "main/").unwrap();
    let mut g = create(&writer, KEY, b"first");
    for _ in 1..512 {
        let SwapOutcome::Applied(next) = writer.swap_register(KEY, g, b"next").unwrap() else {
            panic!()
        };
        g = next;
    }
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    let reads = e.meter().count(S3Op::GetRange);
    let writes = e.meter().count(S3Op::Put);
    assert_eq!(cold.collect_observed().unwrap(), (512, 511));
    assert_eq!(e.meter().count(S3Op::Put) - writes, 513);
    assert_eq!(e.meter().count(S3Op::GetRange) - reads, 512);
}

#[test]
fn stale_retaining_collector_cannot_skip_work_after_conversion() {
    use oss_blob::emulator::hold::Release;
    let (e, writer) = retained();
    let old = LiveStore::open(e.clone(), "main/").unwrap();
    let g = writer
        .read_register(KEY, &mut [0; 32])
        .unwrap()
        .unwrap()
        .generation;
    writer.swap_register(KEY, g, b"third").unwrap();
    let hold = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let stale = scope.spawn(|| old.collect());
        assert!(hold[0].wait_arrived(std::time::Duration::from_secs(5)));
        let result = writer.reclaim_metadata();
        hold[0].release(Release::Land);
        assert_eq!(result.unwrap(), (3, 2));
        assert_eq!(stale.join().unwrap(), Err(BlobError::Conflict));
    });
    assert_eq!(old.collect().unwrap(), (0, 0));
    assert_eq!(read(&old, KEY), b"third");
}

#[test]
fn delayed_publication_cannot_land_in_a_reclaimed_slot() {
    use oss_blob::emulator::hold::Release;
    let e = Arc::new(emulator());
    LiveStore::initialize_retained(&*e, "main/").unwrap();
    let old = LiveStore::open(e.clone(), "main/").unwrap();
    let winner = LiveStore::open(e.clone(), "main/").unwrap();
    let hold = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let delayed = scope.spawn(|| old.create_register(KEY, b"delayed"));
        assert!(hold[0].wait_arrived(std::time::Duration::from_secs(5)));
        let g = create(&winner, KEY, b"first");
        let SwapOutcome::Applied(next) = winner.swap_register(KEY, g, b"second").unwrap() else {
            panic!()
        };
        assert_eq!(winner.collect_observed().unwrap(), (2, 0));
        assert_eq!(winner.reclaim_metadata().unwrap(), (2, 1));
        hold[0].release(Release::Land);
        assert_eq!(
            delayed.join().unwrap().unwrap(),
            SwapOutcome::Conflict(Some(next))
        );
    });
    assert_eq!(read(&LiveStore::open(e, "main/").unwrap(), KEY), b"second");
}

#[test]
#[ignore = "ten million index descriptors and cold GC"]
fn reclaim_ten_million_indices() {
    let e = Arc::new(Emulator::new(12 << 30, 1));
    LiveStore::initialize_retained(&*e, "main/").unwrap();
    let writer = LiveStore::open(e.clone(), "main/").unwrap();
    let before = e.meter().total();
    for n in 0..10_000_000 {
        create(&writer, &format!("main/indices/logs-{n:07}"), b"descriptor");
    }
    let writes = e.meter().total() - before;
    assert_eq!(writes, 10_000_000);
    let g = create(&writer, KEY, b"old");
    writer.fork("keep", None, |_| panic!()).unwrap();
    writer.swap_register(KEY, g, b"latest").unwrap();
    drop(writer);
    let cold = LiveStore::open_view(e.clone(), "main/").unwrap();
    let start = e.meter().total();
    let puts = e.meter().count(S3Op::Put);
    let lists = e.meter().count(S3Op::List);
    let reads = e.meter().count(S3Op::GetRange);
    let result = cold.reclaim_metadata().unwrap();
    let gc = e.meter().total() - start;
    let controls = e.meter().count(S3Op::Put) - puts;
    let discovery = e.meter().count(S3Op::List) - lists;
    let links = e.meter().count(S3Op::GetRange) - reads;
    println!(
        "writes={writes} collection={gc} control_puts={controls} lists={discovery} links={links}"
    );
    assert_eq!(result, (10_000_002, 0));
    assert_eq!(controls, 4884);
    assert_eq!(links, 10_000_002);
    let child = cold.mount("keep").unwrap();
    assert_eq!(read(&child, &KEY[5..]), b"old");
    assert_eq!(read(&child, "indices/logs-5000000"), b"descriptor");
    drop(child);
    cold.retire("keep").unwrap();
    assert_eq!(cold.reclaim_metadata().unwrap(), (1, 1));
    assert_eq!(read(&cold, KEY), b"latest");
}

#[test]
fn live_drop_reclaims_many_child_objects_in_bounded_batches() {
    let (e, s) = catalog();
    s.fork("dev", None, |_| Ok(())).unwrap();
    let view = s.mount("dev").unwrap();
    for i in 0..130 {
        put(&view, &format!("nodelog/test/{i}"), b"log");
    }
    drop(view);
    s.retire("dev").unwrap();
    s.purge("dev").unwrap();
    assert_eq!(s.collect().unwrap(), (0, 0));
    assert_eq!(e.meter().count(S3Op::Delete), 2);
}
