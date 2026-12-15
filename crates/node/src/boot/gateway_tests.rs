//! Local output registration and deadline propagation.
use super::*;
#[test]
fn buffered_outputs_keep_the_earliest_token_deadline() {
    let store = Arc::new(oss_blob::emulator::Emulator::new(8 << 20, 37));
    LiveStore::initialize(&*store, "main/").unwrap();
    let access = LiveStore::open(store.clone(), "main/").unwrap().access();
    let watch = Arc::new(Watch::new(None, access, Duration::from_millis(50), 256));
    let a = "127.0.0.1:1001".parse().unwrap();
    let b = "127.0.0.1:1002".parse().unwrap();
    let track = |addr| watch.track(None, Some(addr), None).ok().unwrap();
    let before = store.meter().total();
    let output = track(a);
    for _ in 0..300 {
        drop(track(b));
    }
    let other = track(b);
    assert!(watch.track(None, Some(a), None).is_err());
    std::thread::sleep(Duration::from_millis(110));
    assert_eq!(before, store.meter().total());
    let ticket = watch.access.output().unwrap();
    assert!(watch.bind(a, None, &ticket).is_ok());
    assert!(!output.expired());
    assert!(watch.bind(a, Some(0), &ticket).is_err());
    assert!(watch.bind(a, Some(u64::MAX), &ticket).is_err());
    assert!(output.expired());
    assert!(!other.expired());
    drop(ticket);
    assert_eq!(watch.access.status().unwrap().registrations, 1);
    drop(output);
    let start = std::time::Instant::now();
    while watch.access.status().unwrap().registrations != 0 {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::yield_now();
    }
    assert!(!track(a).expired());
}

#[test]
fn idle_connections_leave_capacity_for_requests() {
    let store = Arc::new(oss_blob::Emulator::new(8 << 20, 99));
    LiveStore::initialize(&*store, "main/").unwrap();
    let access = LiveStore::open(store.clone(), "main/").unwrap().access();
    let watch = Arc::new(Watch::new(None, access, Duration::from_millis(50), 256));
    let before = store.meter().total();
    let connect = |port| watch.track(None, Some(([127, 0, 0, 1], port).into()), None);
    let sockets: Vec<_> = (1..=256).map(|port| connect(port).ok().unwrap()).collect();
    assert!(connect(257).is_err());
    let requests: Vec<_> = (0..256)
        .map(|_| watch.track(None, None, None).ok().unwrap())
        .collect();
    assert!(watch.track(None, None, None).is_err());
    drop(requests);
    assert!(watch.track(None, None, None).is_ok());
    drop(sockets);
    assert!(connect(257).is_ok());
    assert_eq!(store.meter().total(), before);
}

/// What a request reads before it is admitted: the configuration and both
/// index descriptors when it makes a new registration, the configuration
/// alone when it joins a standing one within the reuse period.
#[test]
fn a_request_joining_a_standing_registration_skips_the_index_check() {
    use oss_mem::{BudgetConfig, Pool};
    let source = Arc::new(oss_blob::Emulator::new(8 << 20, 5));
    LiveStore::initialize(&*source, "main/").unwrap();
    let origin = LiveStore::open(source.clone(), "main/").unwrap();
    let local = Arc::new(oss_blob::Emulator::new(8 << 20, 6));
    let child: Arc<dyn oss_blob::BlobStore> = local.clone();
    let mut buf = vec![0; 4096];
    let record = oss_format::IndexRecord::new("logs", "u1", 1);
    let origin_store: Arc<dyn oss_blob::BlobStore> = Arc::new(origin.clone());
    DescriptorStore::new(origin_store, "main/", DeleteMode::Tombstone)
        .unwrap()
        .create(&record, 0, &mut buf)
        .unwrap();
    DescriptorStore::new(child.clone(), "", DeleteMode::Tombstone)
        .unwrap()
        .create(&record, 0, &mut buf)
        .unwrap();
    let limits = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 64 << 20)
        .unwrap();
    let budget = MemoryBudget::new(&limits);
    let limits = Limits {
        poll: Duration::from_millis(50),
        max: 256,
        reuse: REUSE,
    };
    let gate = Child::new(&origin, &child, "dev", 64 << 10, &budget, None, limits).unwrap();
    let reads = || source.meter().total() + local.meter().total();
    let admit = |held: &Arc<oss_blob::branch::live::Ticket>| {
        gate.renew(held);
        gate.state.config().unwrap();
        gate.checked(held, "logs").unwrap();
    };
    let first = gate.watch.access.output().unwrap();
    let before = reads();
    admit(&first);
    let cold = reads() - before;
    // The security configuration (refreshed on every admission) and the
    // source and child index descriptors.
    assert_eq!(cold, 9, "a new registration reads the source");
    println!("source and child requests to admit under a new registration: {cold}");
    let before = reads();
    for _ in 0..10 {
        admit(&first);
    }
    let joined = (reads() - before) / 10;
    assert_eq!(
        reads() - before,
        60,
        "a joining request reads the configuration only"
    );
    println!("source and child requests to admit a joining request: {joined}");
    std::thread::sleep(fresh_ttl());
    let before = reads();
    admit(&first);
    assert_eq!(reads() - before, cold, "an aged check reads it all again");
    drop(first);
    let second = gate.watch.access.output().unwrap();
    let before = reads();
    admit(&second);
    assert_eq!(
        reads() - before,
        cold,
        "a new registration reads it all again"
    );
}

const REUSE: Duration = Duration::from_secs(1);

fn fresh_ttl() -> Duration {
    REUSE.saturating_add(Duration::from_millis(20))
}

#[test]
fn cancelling_or_shortening_an_output_wakes_its_waiter() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let store = Arc::new(oss_blob::emulator::Emulator::new(8 << 20, 41));
    LiveStore::initialize(&*store, "main/").unwrap();
    let access = LiveStore::open(store, "main/").unwrap().access();
    let watch = Arc::new(Watch::new(None, access, Duration::from_millis(50), 256));
    let addr = "127.0.0.1:1003".parse().unwrap();
    let output = watch.track(None, Some(addr), None).ok().unwrap();
    let woken = Arc::new(AtomicUsize::new(0));
    let count = woken.clone();
    assert!(
        output
            .wake
            .set(Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }))
            .is_ok()
    );
    output.shorten(u64::MAX - 1);
    assert_eq!(woken.load(Ordering::SeqCst), 1, "an earlier deadline wakes");
    assert!(output.active());
    output.cancel();
    assert_eq!(woken.load(Ordering::SeqCst), 2, "cancellation wakes");
    assert!(!output.active());
}
