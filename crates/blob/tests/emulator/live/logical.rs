//! Continuous writers cannot extend the logical capture window.
use super::*;
use oss_blob::emulator::hold::Release;

fn setup() -> (Arc<Emulator>, LiveStore, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let open = || LiveStore::open(e.clone(), "main/").unwrap();
    (e.clone(), open(), open())
}

#[test]
fn logical_cluster_finishes_with_publication_on_every_page() {
    let (e, c, p) = setup();
    let key = "main/indices/logs";
    let mut g = create(&p, key, b"initial");
    let held = e.hold_next(S3Op::List, 64);
    let start = e.meter().total();
    std::thread::scope(|s| {
        let fork = s.spawn(|| c.fork("hot", None, |_| panic!()));
        for (i, page) in held.iter().enumerate() {
            assert!(page.wait_arrived(std::time::Duration::from_secs(5)));
            let n = e.meter().total();
            let SwapOutcome::Applied(next) = p
                .swap_register(key, g, if i < 32 { b"early" } else { b"later" })
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(e.meter().total() - n, 1);
            g = next;
            page.release(Release::Land);
        }
        fork.join().unwrap().unwrap();
    });
    assert!(e.meter().total() - start < 150);
    let live = LiveStore::open(e, "main/").unwrap();
    assert_eq!(read(&live.mount("hot").unwrap(), "indices/logs"), b"early");
    assert_eq!(read(&live, key), b"later");
}

#[test]
fn logical_index_includes_the_gap_and_rebases_over_gc() {
    let (e, _, p) = setup();
    let k = "main/indices/logs";
    let mut g = create(&p, k, b"original");
    let c = LiveStore::open(e.clone(), "main/").unwrap();
    let mut checked = 0;
    c.fork_with_peers(
        "one",
        Some("logs"),
        |d| {
            assert_eq!(d, b"gap");
            checked += 1;
            assert_eq!(p.collect()?.0, 1);
            assert_eq!(
                p.fork("rival", None, |_| panic!()),
                Err(BlobError::Conflict)
            );
            Ok(())
        },
        |msg, answer| {
            answer(&p.checkpoint_message(msg).unwrap());
            for _ in 0..8 {
                let v = if msg[0] == 1 {
                    b"gap".as_slice()
                } else {
                    b"new".as_slice()
                };
                let start = e.meter().total();
                let SwapOutcome::Applied(n) = p.swap_register(k, g, v).unwrap() else {
                    panic!()
                };
                assert_eq!(e.meter().total() - start, 1);
                g = n;
            }
        },
    )
    .unwrap();
    assert_eq!(checked, 1);
    assert_eq!(p.collect().unwrap().0, 24);
    let reopened = LiveStore::open(e, "main/").unwrap();
    assert_eq!(
        read(&reopened.mount("one").unwrap(), "indices/logs"),
        b"gap"
    );
    assert_eq!(read(&reopened, k), b"new");
    reopened.retire("one").unwrap();
    assert!(reopened.collect().unwrap().1 > 0);
}

#[test]
fn descriptor_failure_releases_reservation() {
    let (_, c, p) = setup();
    create(&p, "main/indices/logs", b"original");
    assert_eq!(
        c.fork("one", Some("logs"), |_| Err(BlobError::Denied)),
        Err(BlobError::Denied)
    );
    assert!(p.mount("one").is_err());
    p.fork("one", None, |_| panic!()).unwrap();
    assert_eq!(c.fork("one", None, |_| panic!()), Err(BlobError::Conflict));
}

#[test]
fn late_create_cannot_move_a_completed_logical_cut() {
    let (e, c, p) = setup();
    let k = "main/indices/logs";
    let g = create(&p, k, b"before");
    let held = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|s| {
        let pending = s.spawn(|| p.swap_register(k, g, b"late"));
        assert!(held[0].wait_arrived(std::time::Duration::from_secs(5)));
        c.fork("fixed", None, |_| panic!()).unwrap();
        held[0].release(Release::Land);
        assert!(matches!(
            pending.join().unwrap(),
            Ok(SwapOutcome::Applied(_))
        ));
    });
    p.collect().unwrap();
    let live = LiveStore::open(e, "main/").unwrap();
    assert_eq!(
        read(&live.mount("fixed").unwrap(), "indices/logs"),
        b"before"
    );
    assert_eq!(read(&live, k), b"late");
}

#[test]
#[ignore = "ten million descriptors"]
fn logical_ten_million() {
    let e = Arc::new(Emulator::new(12 << 30, 1));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let p = LiveStore::open(e.clone(), "main/").unwrap();
    let start = e.meter().total();
    for n in 0..10_000_000 {
        create(&p, &format!("main/indices/logs-{n:07}"), b"descriptor");
    }
    let writes = e.meter().total() - start;
    assert_eq!(writes, 10_000_000);
    let start = e.meter().total();
    let c = LiveStore::open(e.clone(), "main/").unwrap();
    let open = e.meter().total() - start;
    let start = e.meter().total();
    let mut reports = 0;
    let mut ongoing = 0;
    c.clone()
        .recoverable()
        .fork_with_peers(
            "all",
            None,
            |_| panic!(),
            |msg, answer| {
                let response = p.checkpoint_message(msg).unwrap();
                for entries in response[17..].chunks(20) {
                    let mut frame = msg.to_vec();
                    frame.extend_from_slice(entries);
                    answer(&frame);
                    if msg[0] == 3 {
                        reports += 1;
                    }
                }
                if msg[0] == 2 {
                    let start = e.meter().total();
                    for n in 0..4096 {
                        create(&p, &format!("main/segments/busy#u#{n}/manifest"), b"later");
                    }
                    ongoing = e.meter().total() - start;
                }
            },
        )
        .unwrap();
    let cluster = e.meter().total() - start - ongoing;
    assert_eq!(reports, 2048);
    assert_eq!(ongoing, 4096);
    assert_eq!(cluster, 3);
    let retry = e.meter().total();
    c.clone()
        .recoverable()
        .fork("all", None, |_| panic!())
        .unwrap();
    assert_eq!(e.meter().total() - retry, 1);
    let start = e.meter().total();
    c.fork("one", Some("logs-5000000"), |d| {
        assert_eq!(d, b"descriptor");
        Ok(())
    })
    .unwrap();
    let index = e.meter().total() - start;
    println!(
        "logical writes={writes} open={open} cluster={cluster} reports={reports} ongoing={ongoing} index={index}"
    );
    assert!(index < 2048);
    super::global::scale(&e, &p);
    let all = c.mount("all").unwrap();
    assert_eq!(read(&all, "indices/logs-5000000"), b"descriptor");
    assert!(all.head("segments/busy#u#0/manifest").unwrap().is_none());
    assert_eq!(
        read(&c.mount("one").unwrap(), "indices/logs-5000000"),
        b"descriptor"
    );
}

#[test]
fn expired_reservation_fences_the_delayed_finalizer() {
    let (e, c, p) = setup();
    let k = "main/indices/logs";
    create(&p, k, b"before");
    let marker = "main/branch-live-v1";
    let result = c.fork("forgotten", Some("logs"), |_| {
        let mut buf = vec![0; 256 * 1024];
        let r = e.read_register(marker, &mut buf)?.unwrap();
        let text = std::str::from_utf8(&buf[..r.len]).unwrap();
        let entry = text.lines().nth(2).unwrap();
        let time = entry.split(':').nth(1).unwrap();
        let expired = text.replacen(entry, &entry.replacen(&format!(":{time}:"), ":0:", 1), 1);
        assert!(matches!(
            e.swap_register(marker, r.generation, expired.as_bytes())?,
            SwapOutcome::Applied(_)
        ));
        assert_eq!(p.collect()?.0, 1);
        p.fork("replacement", None, |_| panic!())?;
        Ok(())
    });
    assert_eq!(result, Err(BlobError::Conflict));
    assert!(p.mount("forgotten").is_err());
    assert_eq!(
        read(&p.mount("replacement").unwrap(), "indices/logs"),
        b"before"
    );
}

#[test]
fn changed_control_forces_a_fresh_lower_bound_on_peer_loss() {
    let (_, c, p) = setup();
    let k = "main/indices/logs";
    let g = create(&p, k, b"first");
    assert!(matches!(
        p.swap_register(k, g, b"second").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(p.collect().unwrap(), (2, 1));
    c.fork_with_peers("missing", None, |_| panic!(), |_, _| {})
        .unwrap();
    assert_eq!(
        read(&c.mount("missing").unwrap(), "indices/logs"),
        b"second"
    );
}

#[test]
fn durable_retry_keeps_the_first_checkpoint() {
    let (e, c, p) = setup();
    let key = "main/indices/logs";
    let g = create(&p, key, b"first");
    c.recoverable()
        .fork("stage", Some("logs"), |_| Ok(()))
        .unwrap();
    let n = e.meter().total();
    p.swap_register(key, g, b"second").unwrap();
    assert_eq!(e.meter().total() - n, 1);
    let restarted = LiveStore::open(e.clone(), "main/").unwrap().recoverable();
    let n = e.meter().total();
    restarted.fork("stage", Some("logs"), |_| panic!()).unwrap();
    assert_eq!(e.meter().total() - n, 1);
    assert_eq!(
        read(&restarted.mount("stage").unwrap(), "indices/logs"),
        b"first"
    );
    assert_eq!(
        restarted.fork("stage", None, |_| panic!()),
        Err(BlobError::Conflict)
    );
    restarted.retire("stage").unwrap();
    assert_eq!(
        restarted.fork("stage", Some("logs"), |_| panic!()),
        Err(BlobError::Conflict)
    );
}

#[test]
fn durable_failed_capture_is_recovered_without_changing_scope() {
    let (e, c, p) = setup();
    let key = "main/indices/logs";
    let g = create(&p, key, b"before");
    assert_eq!(
        c.recoverable()
            .fork("dev", Some("logs"), |_| Err(BlobError::Unavailable)),
        Err(BlobError::Unavailable)
    );
    p.swap_register(key, g, b"newer").unwrap();
    let restarted = LiveStore::open(e, "main/").unwrap().recoverable();
    assert!(restarted.recovery_due());
    restarted
        .branch_status(|name, index, phase| {
            assert_eq!((name, index, phase), ("dev", "logs", "creating"))
        })
        .unwrap();
    restarted
        .unfinished(|name, index, global| {
            assert!(!global);
            assert_eq!(index, Some("logs"));
            restarted.fork(name, index, |d| {
                assert_eq!(d, b"newer");
                Ok(())
            })
        })
        .unwrap();
    restarted.unfinished(|_, _, _| panic!()).unwrap();
    assert!(!restarted.recovery_due());
    restarted
        .branch_status(|name, index, phase| {
            assert_eq!((name, index, phase), ("dev", "logs", "active"))
        })
        .unwrap();
    assert_eq!(
        read(&restarted.mount("dev").unwrap(), "indices/logs"),
        b"newer"
    );
}

#[path = "logical_lifetime.rs"]
mod lifetime;

#[test]
fn plain_cut_cannot_split_a_pack_from_its_dependent_manifest() {
    use oss_blob::branch::live::Partitions;
    use sha2::{Digest, Sha256};
    let (e, c, p) = setup();
    let pack = "main/packs/orders/e=00000000000000000001/00000000000000000001";
    let manifest = "main/segments/logs#u#0/manifest";
    let lane = Partitions::Wide.partition("orders", 0);
    assert_ne!(lane, Partitions::Wide.partition("logs", 0));
    c.fork_with_peers(
        "safe",
        None,
        |_| panic!(),
        |msg, _| {
            if msg[0] != 1 {
                return;
            }
            put(&p, pack, b"payload");
            // The pack writer is ahead of the coordinator, despite publishing first.
            let slot = format!(
                "main/live-journal-v2/w{:02}/18446744073709551614-{:03}",
                lane / 128,
                lane % 128
            );
            let mut raw = get_all(&*e, &slot, ByteRange::Full).unwrap();
            let stamp = u64::MAX.to_be_bytes();
            let digest = Sha256::new()
                .chain_update(1u64.to_be_bytes())
                .chain_update(&raw[8..24])
                .chain_update(stamp)
                .finalize();
            raw[52..60].copy_from_slice(&stamp);
            raw[60..68].copy_from_slice(&digest[..8]);
            put(&*e, &slot, &raw);
            create(&p, manifest, b"reference");
        },
    )
    .unwrap();
    let child = LiveStore::open(e, "main/").unwrap().mount("safe").unwrap();
    assert_eq!(read(&child, &manifest[5..]), b"reference");
    assert_eq!(
        get_all(&child, &pack[5..], ByteRange::Full).unwrap(),
        b"payload"
    );
}

#[test]
fn versioned_capture_retries_unproven_cross_journal_movement() {
    let e = Arc::new(emulator());
    LiveStore::initialize_versioned(&*e, "main/").unwrap();
    let c = LiveStore::open(e.clone(), "main/").unwrap().recoverable();
    let p = LiveStore::open(e.clone(), "main/").unwrap();
    let k = "main/indices/logs";
    let g = create(&p, k, b"initial");
    create(&p, "main/indices/orders", b"other");
    let held = e.hold_next(S3Op::List, 3);
    std::thread::scope(|scope| {
        let fork = scope.spawn(|| c.fork("retry", Some("logs"), |_| panic!()));
        let mut generation = g;
        for (i, h) in held.iter().enumerate() {
            assert!(h.wait_arrived(std::time::Duration::from_secs(5)));
            if i != 0 {
                let SwapOutcome::Applied(next) = p.swap_register(k, generation, b"next").unwrap()
                else {
                    panic!()
                };
                generation = next;
            }
            h.release(Release::Land);
        }
        assert_eq!(fork.join().unwrap(), Err(BlobError::Conflict));
    });
    assert!(c.mount("retry").is_err());
    let reopened = LiveStore::open(e, "main/").unwrap().recoverable();
    reopened
        .fork("retry", Some("logs"), |d| {
            assert_eq!(d, b"next");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        read(&reopened.mount("retry").unwrap(), "indices/logs"),
        b"next"
    );
}
