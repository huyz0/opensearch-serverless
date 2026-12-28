//! Batched discovery of independent publication slots.
use super::*;
#[test]
fn thousands_of_journals_share_fork_discovery() {
    let e = Arc::new(Emulator::new(128 << 20, 1));
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap();
    let puts = e.meter().count(S3Op::Put);
    let before = e.meter().total();
    for n in 0..4096 {
        create(&a, &format!("main/segments/logs#u#{n}/manifest"), b"first");
    }
    assert_eq!(e.meter().total() - before, 4096);
    assert_eq!(e.meter().count(S3Op::Put) - puts, 4096);
    let lists = e.meter().count(S3Op::List);
    let before = e.meter().total();
    a.fork("all", None, |_| panic!()).unwrap();
    assert_eq!(e.meter().total() - before, 66);
    assert_eq!(e.meter().count(S3Op::List) - lists, 64);
    let reopened = LiveStore::open(e.clone(), "main/").unwrap();
    let all = reopened.mount("all").unwrap();
    for n in [0, 64, 2048, 4095] {
        assert_eq!(
            read(&all, &format!("segments/logs#u#{n}/manifest")),
            b"first"
        );
    }
}
#[test]
#[ignore = "ten million descriptors"]
fn wide_ten_million() {
    use oss_blob::branch::live::{Partitions, WIDE};
    let e = Arc::new(Emulator::new(12 << 30, 1));
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap();
    let before = e.meter().total();
    let mut depths = [0u32; WIDE];
    for n in 0..10_000_000 {
        let name = format!("logs-{n:07}");
        depths[usize::from(Partitions::Wide.partition(&name, 0))] += 1;
        create(&a, &format!("main/indices/{name}"), b"descriptor");
    }
    let writes = e.meter().total() - before;
    let before = e.meter().total();
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    let startup = e.meter().total() - before;
    let before = e.meter().total();
    cold.fork("all", None, |_| panic!()).unwrap();
    let cluster = e.meter().total() - before;
    println!(
        "cumulative LISTs through cluster fork={} HEADs={}",
        e.meter().count(S3Op::List),
        e.meter().count(S3Op::Head)
    );
    let before = e.meter().total();
    cold.fork("one", Some("logs-5000000"), |d| {
        assert_eq!(d, b"descriptor");
        Ok(())
    })
    .unwrap();
    let index = e.meter().total() - before;
    println!(
        "min={:?} max={:?} writes={writes} startup={startup} cluster={cluster} index={index}",
        depths.iter().min(),
        depths.iter().max()
    );
    assert_eq!(writes, 10_000_000);
    assert!(cluster < 2048);
    let start = e.meter().total();
    let lists = e.meter().count(S3Op::List);
    let mut ongoing = 0;
    cold.fork_with_peers(
        "pivot",
        None,
        |_| panic!(),
        |msg, reply| {
            reply(&a.checkpoint_message(msg).unwrap());
            if msg[0] == 2 {
                let prior = e.meter().total();
                for n in 0..1024 {
                    create(&a, &format!("main/indices/new-{n:07}"), b"after");
                }
                ongoing = e.meter().total() - prior;
            }
        },
    )
    .unwrap();
    let coordinated = e.meter().total() - start - ongoing;
    println!(
        "peer fork={coordinated} lists={} ongoing={ongoing}",
        e.meter().count(S3Op::List) - lists
    );
    assert!(coordinated < cluster);
    assert_eq!(ongoing, 1024);
    let pivot = cold.mount("pivot").unwrap();
    assert!(pivot.head("indices/new-0000000").unwrap().is_none());
    assert_eq!(read(&pivot, "indices/logs-5000000"), b"descriptor");
    // Exercise every journal while the checkpoint is outstanding. Split
    // actual successful creation receipts into 2048 two-journal reports.
    let start = e.meter().total();
    let puts = e.meter().count(S3Op::Put);
    let lists = e.meter().count(S3Op::List);
    let mut reports = 0;
    cold.fork_with_peers(
        "busy",
        None,
        |_| panic!(),
        |msg, reply| {
            let response = a.checkpoint_message(msg).unwrap();
            if msg[0] == 2 {
                reply(&response);
                for i in 0..4096 {
                    create(&a, &format!("main/segments/busy#u#{i}/manifest"), b"post");
                }
            } else {
                for entries in response[17..].chunks(20) {
                    let mut frame = msg.to_vec();
                    frame.extend_from_slice(entries);
                    reply(&frame);
                    if msg[0] == 3 {
                        reports += 1;
                    }
                }
            }
        },
    )
    .unwrap();
    let busy = e.meter().total() - start;
    println!("fully witnessed requests={busy} reports={reports}");
    assert_eq!(reports, 2048);
    assert_eq!(busy, 4098);
    assert_eq!(e.meter().count(S3Op::List), lists);
    assert_eq!(e.meter().count(S3Op::Put) - puts, 4097);
    let busy = cold.mount("busy").unwrap();
    assert_eq!(read(&busy, "indices/new-0000000"), b"after");
    assert!(busy.head("segments/busy#u#0/manifest").unwrap().is_none());
    let all = cold.mount("all").unwrap();
    let one = cold.mount("one").unwrap();
    for n in [0, 5_000_000, 9_999_999] {
        let k = format!("indices/logs-{n:07}");
        assert_eq!(read(&all, &k), b"descriptor");
        assert_eq!(one.head(&k).unwrap().is_some(), n == 5_000_000);
    }
}
fn journal(lane: u16) -> String {
    use oss_blob::branch::live::Partitions;
    let shard = (0..4096)
        .find(|&s| Partitions::Wide.partition("logs", s) == lane)
        .unwrap();
    format!("main/segments/logs#u#{shard}/manifest")
}

#[test]
fn skewed_history_probes_quiet_journals_and_recovers_a_stale_host() {
    let e = Arc::new(emulator());
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap();
    let b = LiveStore::open(e.clone(), "main/").unwrap();
    let hot = journal(0);
    let slow = journal(1);
    let mut g = create(&a, &slow, b"old");
    for _ in 0..8 {
        let SwapOutcome::Applied(next) = a.swap_register(&slow, g, b"quiet").unwrap() else {
            panic!()
        };
        g = next;
    }
    for _ in 0..24_020 {
        put(&a, &hot, b"hot");
    }
    let before = e.meter().total();
    a.fork("all", None, |_| panic!()).unwrap();
    let cost = e.meter().total() - before;
    println!("skewed cluster requests={cost}");
    assert!(cost < 400);
    assert_eq!(read(&b, &slow), b"quiet");
    assert!(matches!(
        b.swap_register(&slow, g, b"later"),
        Ok(SwapOutcome::Applied(_))
    ));
    let child = LiveStore::open(e.clone(), "main/")
        .unwrap()
        .mount("all")
        .unwrap();
    assert_eq!(read(&child, &slow[5..]), b"quiet");
    let before = e.meter().total();
    let mut seen = 0;
    // LIST: shard recovery touches a single journal.
    b.list_prefix(
        slow.strip_suffix("manifest").unwrap(),
        None,
        8,
        &mut |_, _| seen += 1,
    )
    .unwrap();
    assert_eq!(seen, 1);
    assert!(e.meter().total() - before < 5);
}

#[test]
fn wide_collector_rotates_past_busy_journals_and_preserves_pins() {
    let e = Arc::new(emulator());
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap();
    let keys: Vec<_> = (0..129).map(journal).collect();
    for k in &keys {
        create(&a, k, b"original");
    }
    a.fork("cut", None, |_| panic!()).unwrap();
    for k in &keys {
        for v in [b"changed".as_slice(), b"latest"] {
            let mut buf = [0; 32];
            let g = a.read_register(k, &mut buf).unwrap().unwrap().generation;
            assert!(matches!(
                a.swap_register(k, g, v),
                Ok(SwapOutcome::Applied(_))
            ));
        }
    }
    let lists = e.meter().count(S3Op::List);
    assert_eq!(a.collect().unwrap(), (128, 0));
    assert_eq!(e.meter().count(S3Op::List), lists);
    let b = LiveStore::open(e.clone(), "main/").unwrap();
    assert_eq!(b.collect().unwrap(), (128, 0));
    while b.collect().unwrap().0 == 128 {}
    let child = b.mount("cut").unwrap();
    for k in &keys {
        assert_eq!(read(&child, &k[5..]), b"original");
    }
    b.retire("cut").unwrap();
    let mut released = 0;
    loop {
        let (n, m) = a.collect().unwrap();
        released += m;
        if n < 128 {
            break;
        }
    }
    assert_eq!(released, 129);
}

#[test]
fn wide_fork_retries_when_a_group_changes_between_sweeps() {
    use oss_blob::emulator::hold::Release;
    let e = Arc::new(emulator());
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap();
    let k = journal(0);
    let held = e.hold_next(S3Op::List, 2);
    std::thread::scope(|scope| {
        let fork = scope.spawn(|| a.fork("consistent", None, |_| panic!()));
        for (i, h) in held.iter().enumerate() {
            assert!(h.wait_arrived(std::time::Duration::from_secs(10)));
            if i == 1 {
                create(&a, &k, b"during");
            }
            h.release(Release::Land);
        }
        fork.join().unwrap().unwrap();
    });
    assert_eq!(read(&a.mount("consistent").unwrap(), &k[5..]), b"during");
}

#[test]
fn wide_rejects_a_malformed_slot_instead_of_pinning_a_partial_cut() {
    let e = Arc::new(emulator());
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/live-journal-v2/w00/18446744073709551614-128";
    put(&*e, key, b"invalid lane");
    assert!(matches!(
        a.fork("bad", None, |_| panic!()),
        Err(BlobError::Protocol(_))
    ));
    assert!(a.mount("bad").is_err());
    assert!(LiveStore::open(e, "main/").is_err());
}
