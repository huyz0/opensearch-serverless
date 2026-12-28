use super::*;
const K: &str = "main/indices/logs";
fn setup() -> (Arc<Emulator>, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize_versioned(&*e, "main/").unwrap();
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    (e, s)
}
#[test]
fn warm_cas_and_exact_reclamation() {
    let (e, s) = setup();
    let before = e.meter().total();
    let g = create(&s, K, b"old");
    let bytes = e.stored_bytes();
    assert!(matches!(
        s.swap_register(K, g, b"new"),
        Ok(SwapOutcome::Applied(_))
    ));
    assert_eq!(e.meter().total() - before, 2);
    let puts = e.meter().count(S3Op::Put);
    assert_eq!(s.collect_observed().unwrap().1, 1);
    assert_eq!(e.meter().count(S3Op::Put), puts);
    assert_eq!(e.meter().count(S3Op::Delete), 1);
    assert_eq!(e.stored_bytes(), bytes);
    assert_eq!(read(&LiveStore::open(e, "main/").unwrap(), K), b"new");
}

use oss_blob::{branch::live::CutStep, emulator::hold::Release};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
fn swap(s: &LiveStore, g: u64, v: &[u8]) -> u64 {
    let SwapOutcome::Applied(next) = s.swap_register(K, g, v).unwrap() else {
        panic!()
    };
    next
}
#[test]
fn delayed_cas_loses_after_delete_and_a_lost_ack_is_not_replayed() {
    let (e, s) = setup();
    let g = create(&s, K, b"a");
    let peer = LiveStore::open(e.clone(), "main/").unwrap();
    let h = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let stale = scope.spawn(|| peer.swap_register(K, g, b"stale"));
        assert!(h[0].wait_arrived(Duration::from_secs(5)));
        e.lose_response_next(S3Op::Put, 1);
        let n = swap(&s, g, b"b");
        assert_eq!(s.collect_observed().unwrap().1, 1);
        h[0].release(Release::Land);
        assert_eq!(
            stale.join().unwrap().unwrap(),
            SwapOutcome::Conflict(Some(n))
        );
    });
    assert_eq!(read(&peer, K), b"b");
}
#[test]
fn interrupted_delete_restarts_from_version_history() {
    for lost in [true, false] {
        let (e, s) = setup();
        let g = create(&s, K, b"old");
        let bytes = e.stored_bytes();
        swap(&s, g, b"new");
        if lost {
            e.lose_response_next(S3Op::Delete, 1)
        } else {
            e.fail_next(S3Op::Delete, 1)
        }
        assert!(s.collect_observed().is_err());
        drop(s);
        let other = LiveStore::open(e.clone(), "main/").unwrap();
        assert_eq!(other.collect_observed().unwrap().1, usize::from(!lost));
        assert_eq!(e.stored_bytes(), bytes);
        assert_eq!(read(&other, K), b"new");
    }
}
#[test]
fn a_fork_after_the_last_pin_check_reads_the_new_head() {
    let (e, s) = setup();
    let peer = LiveStore::open(e.clone(), "main/").unwrap();
    let g = create(&s, K, b"old");
    swap(&s, g, b"new");
    let h = e.hold_next(S3Op::Delete, 1);
    std::thread::scope(|scope| {
        let gc = scope.spawn(|| s.collect_observed());
        assert!(h[0].wait_arrived(Duration::from_secs(5)));
        let fork = peer.fork("pin", None, |_| panic!());
        h[0].release(Release::Land);
        fork.unwrap();
        gc.join().unwrap().unwrap();
    });
    assert_eq!(read(&peer.mount("pin").unwrap(), "indices/logs"), b"new");
}
#[test]
fn pending_cut_blocks_collection_even_across_a_host_restart() {
    let (e, s) = setup();
    let g = create(&s, K, b"old");
    let peer = LiveStore::open(e.clone(), "main/").unwrap();
    peer.fork("index", Some("logs"), |d| {
        assert_eq!(d, b"old");
        swap(&s, g, b"new");
        assert_eq!(
            LiveStore::open(e.clone(), "main/")?.collect_observed()?.1,
            0
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(s.collect_observed().unwrap().1, 0);
    let other = LiveStore::open_view(e.clone(), "main/").unwrap();
    assert_eq!(read(&other.mount("index").unwrap(), "indices/logs"), b"old");
    other.retire("index").unwrap();
    assert_eq!(other.collect().unwrap().1, 1);
    assert!(other.reclaim_metadata().is_err());
}
#[test]
fn deep_cold_cut_and_restart_recover_across_pages() {
    let (e, s) = setup();
    let mut g = create(&s, K, b"abc");
    s.fork("all", None, |_| panic!()).unwrap();
    for _ in 0..300 {
        g = swap(&s, g, b"xyz");
    }
    drop(s);
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    assert_eq!(read(&cold.mount("all").unwrap(), "indices/logs"), b"abc");
    let puts = e.meter().count(S3Op::Put);
    let mut removed = 0;
    while cold.take_dirty() {
        removed += cold.collect_observed().unwrap().1;
    }
    assert_eq!(removed, 299);
    assert_eq!(e.meter().count(S3Op::Put), puts);
    assert_eq!(
        read(
            &LiveStore::open_view(e, "main/")
                .unwrap()
                .mount("all")
                .unwrap(),
            "indices/logs"
        ),
        b"abc"
    );
}
#[test]
fn mixed_paths_remain_addressable_after_gc() {
    let (e, s) = setup();
    let prefix = "main/segments/logs#u#0/";
    let mut keys = Vec::new();
    for n in 0..64 {
        let k = format!("{prefix}file-{n:03}/manifest");
        let g = create(&s, &k, &[n]);
        keys.push((k, g));
    }
    s.fork("snapshot", None, |_| panic!()).unwrap();
    for (k, g) in keys.iter().rev() {
        let SwapOutcome::Applied(n) = s.swap_register(k, *g, b"discard").unwrap() else {
            panic!()
        };
        s.swap_register(k, n, b"latest").unwrap();
    }
    drop(s);
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    while cold.take_dirty() {
        cold.collect_observed().unwrap();
    }
    let child = cold.mount("snapshot").unwrap();
    for (i, (k, _)) in keys.iter().enumerate() {
        assert!(cold.head(k).unwrap().is_some(), "live {k}");
        assert!(child.head(&k[5..]).unwrap().is_some(), "child {k}");
        assert_eq!(read(&cold, k), b"latest");
        assert_eq!(read(&child, &k[5..]), [i as u8]);
    }
    // LIST: tree enumeration should cover exactly the current leaves.
    assert_eq!(
        cold.list_prefix(prefix, None, 128, &mut |_, _| {})
            .unwrap()
            .keys,
        64
    );
}
#[test]
#[ignore = "10 million versioned descriptors"]
fn versioned_ten_million_indices() {
    let e = Arc::new(Emulator::new(14 << 30, 1));
    LiveStore::initialize_versioned(&*e, "main/").unwrap();
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    let start = e.meter().total();
    for n in 0..10_000_000 {
        create(&s, &format!("main/indices/logs-{n:07}"), b"descriptor");
    }
    let writes = e.meter().total() - start;
    assert_eq!(writes, 10_000_000);
    let start = e.meter().total();
    s.fork("all", None, |_| panic!()).unwrap();
    let fork = e.meter().total() - start;
    assert_eq!(fork, 8205);
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(!cold.take_dirty());
    let child = LiveStore::open_view(e.clone(), "main/")
        .unwrap()
        .mount("all")
        .unwrap();
    assert_eq!(read(&child, "indices/logs-5000000"), b"descriptor");
    let puts = e.meter().count(S3Op::Put);
    assert_eq!(s.collect_observed().unwrap().1, 0);
    assert_eq!(e.meter().count(S3Op::Put), puts);
    println!("writes={writes} fork={fork} heads={}", e.object_count());
}
#[test]
fn global_branch_keeps_causal_predecessors_during_churn() {
    let (e, c) = setup();
    let p = LiveStore::open(e.clone(), "main/").unwrap();
    let bit = Arc::new(AtomicBool::new(false));
    let key = "main/indices/logs";
    let mut g = create(&p, key, b"initial");
    c.fork_global(
        "cut",
        Some("logs"),
        |d| {
            assert_eq!(d, b"before");
            Ok(())
        },
        |phase, id, reply| {
            match phase {
                CutStep::Arm => {
                    let b = bit.clone();
                    reply(&p.arm_cut(id, Arc::new(move || Some(b.load(Ordering::Acquire))))?);
                }
                CutStep::Flip => bit.store(true, Ordering::Release),
                CutStep::Report => reply(&p.cut_report(id)?),
                CutStep::Finish => {
                    p.finish_cut(id);
                    return Ok(());
                }
            }
            let start = e.meter().total();
            for _ in 0..12 {
                let SwapOutcome::Applied(next) = p.swap_register(
                    key,
                    g,
                    if bit.load(Ordering::Acquire) {
                        b"after"
                    } else {
                        b"before"
                    },
                )?
                else {
                    panic!()
                };
                g = next;
            }
            assert_eq!(e.meter().total() - start, 12);
            Ok(())
        },
    )
    .unwrap();
    p.collect().unwrap();
    let live = LiveStore::open(e, "main/").unwrap();
    assert_eq!(read(&live.mount("cut").unwrap(), "indices/logs"), b"before");
    assert_eq!(read(&live, key), b"after");
}

#[test]
fn manual_pass_reaches_the_tail_and_skips_insert_only_journals() {
    let (e, s) = setup();
    let mut g = create(&s, K, b"aaa");
    create(&s, "main/segments/logs#u#0/manifest", b"manifest");
    assert!(!LiveStore::open(e.clone(), "main/").unwrap().take_dirty());
    for _ in 0..256 {
        g = swap(&s, g, b"bbb");
    }
    let c = LiveStore::open_view(e.clone(), "main/").unwrap();
    let puts = e.meter().count(S3Op::Put);
    let deletes = e.meter().count(S3Op::Delete);
    assert_eq!(c.collect().unwrap(), (258, 256));
    assert_eq!(e.meter().count(S3Op::Delete) - deletes, 256);
    assert_eq!(e.meter().count(S3Op::Put), puts);
    assert_eq!(read(&c, K), b"bbb");
    assert_eq!(read(&c, "main/segments/logs#u#0/manifest"), b"manifest");
}
#[test]
fn history_failure_never_deletes_unproven_versions() {
    let (e, s) = setup();
    let mut g = create(&s, K, b"aaa");
    for _ in 0..40 {
        g = swap(&s, g, b"bbb");
    }
    e.fail_next(S3Op::List, 1);
    assert!(s.collect_observed().is_err());
    assert_eq!(e.meter().count(S3Op::Delete), 0);
    assert!(s.take_dirty());
    assert_eq!(s.collect_observed().unwrap().1, 40);
    assert_eq!(read(&s, K), b"bbb");
}

#[test]
fn unrelated_publications_do_not_reset_orphan_age() {
    let (e, s) = setup();
    create(&s, K, b"old");
    e.advance_clock(60000);
    create(&s, "main/segments/logs#u#0/manifest", b"new");
    assert_eq!(s.age_millis(K).unwrap(), Some(60000));
    assert_eq!(
        s.age_millis("main/segments/logs#u#0/manifest").unwrap(),
        Some(0)
    );
}
