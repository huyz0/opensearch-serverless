//! Branch expiry, gateway admission and retirement.
use super::*;
#[test]
fn retiring_protects_shared_data_until_the_last_mount_drains() {
    let (e, c, p) = setup();
    let key = "main/indices/logs";
    let g = create(&p, key, b"before");
    let source = c.recoverable();
    source.fork("dev", None, |_| panic!()).unwrap();
    let old = source.mount("dev").unwrap();
    let other = p.mount("dev").unwrap();
    p.swap_register(key, g, b"later").unwrap();
    source.retire("dev").unwrap();
    assert!(p.mount("dev").is_err());
    assert_eq!(p.purge("dev"), Err(BlobError::Conflict));
    assert_eq!(p.collect().unwrap().1, 0);
    drop(old);
    assert_eq!(p.purge("dev"), Err(BlobError::Conflict));
    drop(other);
    let reopened = LiveStore::open(e, "main/").unwrap();
    reopened.collect().unwrap();
    reopened.purge("dev").unwrap();
    assert_eq!(read(&p, key), b"later");
}

#[test]
fn durable_deadline_and_session_costs() {
    let (e, c, p) = setup();
    let source = c.recoverable();
    source.fork("expire", None, |_| panic!()).unwrap();
    let n = e.meter().total();
    let child = p.mount("expire").unwrap();
    assert_eq!(e.meter().total() - n, 2);
    let n = e.meter().total();
    p.expire_due().unwrap();
    assert_eq!(e.meter().total(), n);
    assert!(source.expire_at("expire", 0).is_err());
    source.expire_at("expire", 1).unwrap();
    assert!(p.mount("expire").is_err());
    assert!(p.purge("expire").is_err());
    p.branch_status(|_, _, phase| assert_eq!(phase, "retiring"))
        .unwrap();
    let n = e.meter().total();
    drop(child);
    assert_eq!(e.meter().total() - n, 2);
    let restarted = LiveStore::open(e, "main/").unwrap();
    assert!(restarted.take_dirty());
    restarted.collect().unwrap();
    restarted
        .branch_status(|_, _, phase| assert_eq!(phase, "retired"))
        .unwrap();
    assert!(restarted.mount("expire").is_err());
}

#[test]
fn status_pages_and_drain_fence_a_running_read() {
    let (e, c, p) = setup();
    create(&p, "main/indices/logs", b"data");
    let c = c.recoverable();
    c.fork("a", None, |_| panic!()).unwrap();
    c.fork("b", Some("logs"), |_| Ok(())).unwrap();
    let child = c.mount("a").unwrap();
    let n = e.meter().total();
    assert!(
        c.status_page(None, 1, |s| assert_eq!((s.name, s.mounts), ("a", 1)))
            .unwrap()
    );
    assert!(
        !c.status_page(Some("a"), 1, |s| assert_eq!(
            (s.name, s.index),
            ("b", "logs")
        ))
        .unwrap()
    );
    assert_eq!(e.meter().total() - n, 2);
    assert!(c.status_page(None, 129, |_| panic!()).is_err());
    let held = e.hold_next(S3Op::Get, 1);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| read(&child, "indices/logs"));
        assert!(held[0].wait_arrived(std::time::Duration::from_secs(5)));
        child.drain_session();
        assert!(!child.serving());
        assert!(child.head("indices/logs").is_err());
        c.retire("a").unwrap();
        assert_eq!(c.purge("a"), Err(BlobError::Conflict));
        held[0].release(Release::Land);
        assert_eq!(reader.join().unwrap(), b"data");
    });
    c.collect().unwrap();
    c.status_page(None, 1, |s| {
        assert_eq!((s.mounts, s.phase, s.purged), (0, "retired", true))
    })
    .unwrap();
}

#[test]
fn lost_mount_reply_and_remote_recovery_hints() {
    let (e, c, p) = setup();
    let source = c.recoverable();
    source.fork("test", None, |_| panic!()).unwrap();
    e.lose_response_next(S3Op::Put, 1);
    drop(source.mount("test"));
    source
        .status_page(None, 1, |s| assert_eq!(s.mounts, 0))
        .unwrap();
    assert!(!p.recovery_due());
    for name in ["a", "b", "c", "d", "e"] {
        assert_eq!(
            source.fork_global(
                name,
                None,
                |_| panic!(),
                |_, _, _| Err(BlobError::Unavailable)
            ),
            Err(BlobError::Unavailable)
        );
    }
    p.collect().unwrap();
    assert!(p.recovery_due());
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..5 {
        let _ = p.unfinished(|name, _, global| {
            assert!(global);
            seen.insert(name.to_owned());
            Err(BlobError::Unavailable)
        });
    }
    assert_eq!(seen.len(), 5);
}

#[test]
fn scheduled_expiration_refuses_cached_work_and_drains_a_live_mount() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let (e, c, p) = setup();
    let source = c.recoverable();
    source.fork("short", None, |_| panic!()).unwrap();
    let deadline = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 2;
    source.expire_at("short", deadline).unwrap();
    let child = p.mount("short").unwrap();
    assert!(child.serving());
    let restart = LiveStore::open(e, "main/").unwrap();
    std::thread::sleep(
        (UNIX_EPOCH + Duration::from_secs(deadline))
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    );
    restart.expire_due().unwrap();
    assert_eq!(restart.purge("short"), Err(BlobError::Conflict));
    assert!(!child.serving());
    assert!(child.read_register("indices/logs", &mut [0; 32]).is_err());
    restart.purge("short").unwrap();
}

#[test]
fn status_skips_cold_journal_discovery() {
    let (e, c, _) = setup();
    c.recoverable().fork("test", None, |_| panic!()).unwrap();
    let n = e.meter().total();
    let lists = e.meter().count(S3Op::List);
    let mut seen = false;
    assert!(
        !LiveStore::status_at(&*e, "main/", None, |s| {
            assert_eq!(s.name, "test");
            seen = true;
        })
        .unwrap()
    );
    assert!(seen);
    assert_eq!(e.meter().total() - n, 1);
    assert_eq!(e.meter().count(S3Op::List), lists);
}

#[test]
fn closed_mount_waits_a_full_grant_plus_the_deployment_bound_after_restart() {
    let (e, c, p) = setup();
    let c = c.recoverable();
    c.fork("old", None, |_| panic!()).unwrap();
    c.fork("open", None, |_| panic!()).unwrap();
    let child = p.mount("old").unwrap();
    let active = p.mount("open").unwrap();
    c.retire("old").unwrap();
    let restart = LiveStore::open(e.clone(), "main/").unwrap();
    let n = e.meter().total();
    restart.reap_closed(1).unwrap();
    assert_eq!(e.meter().total(), n);
    assert_eq!(p.purge("old"), Err(BlobError::Conflict));
    std::thread::sleep(std::time::Duration::from_secs(16));
    let later = LiveStore::open(e.clone(), "main/").unwrap();
    let n = e.meter().total();
    restart.reap_closed(0).unwrap();
    later.reap_closed(1).unwrap();
    assert_eq!(e.meter().total(), n);
    assert_eq!(p.purge("old"), Err(BlobError::Conflict));
    restart.reap_closed(1).unwrap();
    assert!(restart.take_dirty());
    p.purge("old").unwrap();
    assert!(p.mount("old").is_err());
    assert!(p.mount("open").is_ok());
    drop((child, active));
}

#[test]
fn gateway_fence_waits_for_every_registered_request() {
    use std::time::Duration;
    let (e, c, p) = setup();
    let source = c.access();
    let remote = p.access();
    let wait = Duration::from_secs(5);
    assert!(remote.enter("dev", "logs", "rita", false).is_err());
    source
        .set("dev", "logs", "rita", Some(false), wait)
        .unwrap();
    assert!(remote.enter("dev", "logs", "rita", true).is_err());
    assert!(remote.enter("dev", "other", "rita", false).is_err());
    assert!(remote.enter("dev", "logs", "rita\nx", false).is_err());
    let reader = remote.enter("dev", "logs", "rita", false).unwrap();
    assert!(source.fence(Duration::ZERO).is_err());
    drop(reader);
    source.set("dev", "logs", "rita", Some(true), wait).unwrap();
    let first = remote.enter("dev", "logs", "rita", true).unwrap();
    let second = source.enter("dev", "logs", "rita", false).unwrap();
    std::thread::scope(|scope| {
        let revoke = scope.spawn(|| source.set("dev", "logs", "rita", None, wait));
        let start = std::time::Instant::now();
        while remote.accepting().unwrap() {
            assert!(start.elapsed() < wait);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(remote.enter("dev", "logs", "rita", false).is_err());
        assert!(
            LiveStore::open(e.clone(), "main/")
                .unwrap()
                .access()
                .enter("dev", "logs", "rita", false)
                .is_err()
        );
        drop(first);
        assert!(!revoke.is_finished());
        drop(second);
        revoke.join().unwrap().unwrap();
    });
    assert!(remote.enter("dev", "logs", "rita", false).is_err());
    let held = source.fence(wait).unwrap();
    assert!(remote.fence(wait).is_err());
    drop(held);
    assert!(remote.accepting().unwrap());
}

#[test]
fn gateway_recovers_ambiguous_changes_and_keeps_timed_out_revocations_closed() {
    use std::time::Duration;
    let (e, c, p) = setup();
    let source = c.access();
    let peer = p.access();
    let n = e.meter().total();
    source
        .set("dev", "logs", "sam", Some(true), Duration::ZERO)
        .unwrap();
    assert_eq!(e.meter().total() - n, 2);
    e.lose_response_next(S3Op::Put, 1);
    drop(source.fence(Duration::ZERO));
    assert!(peer.accepting().unwrap());
    let n = e.meter().total();
    let active = peer.enter("dev", "logs", "sam", true).unwrap();
    assert_eq!(e.meter().total() - n, 2);
    assert!(
        source
            .set("dev", "logs", "sam", None, Duration::ZERO)
            .is_err()
    );
    assert!(!peer.accepting().unwrap());
    assert!(peer.enter("dev", "logs", "sam", false).is_err());
    e.lose_response_next(S3Op::Put, 1);
    drop(active);
    assert!(source.accepting().unwrap());
    assert!(peer.enter("dev", "logs", "sam", false).is_err());
    let held = source.fence(Duration::ZERO).unwrap();
    e.lose_response_next(S3Op::Put, 1);
    drop(held);
    assert!(peer.accepting().unwrap());
}

#[test]
fn gateway_budget_precedes_storage_and_source_publications_stay_independent() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let (e, c, p) = setup();
    let key = "main/indices/logs";
    let generation = create(&p, key, b"first");
    let bytes = 3 * 65536;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::RequestBodies, bytes)
            .unwrap(),
    );
    let board = c.access().budgeted(&budget);
    let taken = budget.try_reserve(Pool::RequestBodies, 1).unwrap();
    let n = e.meter().total();
    assert!(board.accepting().is_err());
    assert_eq!(n, e.meter().total());
    drop(taken);
    board
        .set("dev", "logs", "u", Some(false), std::time::Duration::ZERO)
        .unwrap();
    let active = board.enter("dev", "logs", "u", false).unwrap();
    let n = e.meter().total();
    assert!(matches!(
        p.swap_register(key, generation, b"second").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(e.meter().total() - n, 1);
    let n = e.meter().total();
    drop(active);
    assert_eq!(e.meter().total() - n, 2);
    assert_eq!(budget.in_use(Pool::RequestBodies), 0);
}

#[test]
fn gateway_coalesces_overlap_without_sharing_permissions() {
    let (e, c, p) = setup();
    let a = c.access();
    let other = p.access();
    let wait = std::time::Duration::ZERO;
    a.set("dev", "logs", "reader", Some(false), wait).unwrap();
    let before = e.meter().total();
    assert!(a.enter("dev", "logs", "unknown", false).is_err());
    assert_eq!(e.meter().total() - before, 1);
    let first = a.enter("dev", "logs", "reader", false).unwrap();
    let n = e.meter().total();
    let last = a.enter("dev", "logs", "reader", false).unwrap();
    drop(first);
    assert_eq!(e.meter().total() - n, 1);
    assert!(a.enter("dev", "logs", "reader", true).is_err());
    assert!(a.enter("dev", "logs", "unknown", false).is_err());
    assert!(other.set("dev", "logs", "reader", None, wait).is_err());
    assert!(!a.accepting().unwrap());
    e.fail_next(S3Op::Put, 4);
    drop(last);
    let start = std::time::Instant::now();
    while !other.accepting().unwrap() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(a.enter("dev", "logs", "reader", false).is_err());
}

#[test]
fn gateway_grants_extend_beyond_one_page() {
    let (e, c, p) = setup();
    let a = c.access();
    let wait = std::time::Duration::ZERO;
    let name = |i| format!("user{i:0240}");
    for i in 0..300 {
        a.set("dev", "logs", &name(i), Some(false), wait).unwrap();
    }
    let remote = p.access();
    let n = e.meter().total();
    let held = remote.enter("dev", "logs", &name(299), false).unwrap();
    assert_eq!(e.meter().total() - n, 3);
    assert!(remote.enter("dev", "logs", &name(299), true).is_err());
    assert!(a.set("dev", "logs", &name(299), None, wait).is_err());
    assert!(!remote.accepting().unwrap());
    drop(held);
    assert!(remote.accepting().unwrap());
    assert!(remote.enter("dev", "logs", &name(299), false).is_err());
    a.set("dev", "logs", &name(299), Some(true), wait).unwrap();
    assert!(remote.enter("dev", "logs", &name(299), true).is_ok());
    assert!(remote.enter("dev", "logs", &name(0), false).is_ok());
    assert!(remote.enter("dev", "logs", &name(301), false).is_err());
}

#[path = "gateway_process.rs"]
mod process;

#[test]
fn gateway_stalled_admission_does_not_extend_the_drain() {
    use std::time::Duration;
    let (e, c, p) = setup();
    let a = c.access();
    let source = p.access();
    source
        .set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    let active = a.output().unwrap();
    let held = e.hold_next(S3Op::Get, 1);
    std::thread::scope(|scope| {
        let joining = scope.spawn(|| a.enter("dev", "logs", "sam", false));
        assert!(held[0].wait_arrived(Duration::from_secs(5)));
        assert!(
            source
                .set("dev", "logs", "sam", None, Duration::ZERO)
                .is_err()
        );
        drop(active);
        let drained = source.accepting().unwrap();
        held[0].release(Release::Land);
        assert!(drained);
        assert!(joining.join().unwrap().is_err());
    });
    let fence = source.fence(Duration::ZERO).unwrap();
    assert_eq!(source.status().unwrap().phase, "exclusive");
    assert!(a.output().is_err());
    drop(fence);
    assert_eq!(source.status().unwrap().phase, "open");
}
