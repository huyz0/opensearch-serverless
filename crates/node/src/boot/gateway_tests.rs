//! Local output registration and deadline propagation.
use super::*;
#[test]
fn buffered_outputs_keep_the_earliest_token_deadline() {
    let store = Arc::new(oss_blob::emulator::Emulator::new(8 << 20, 37));
    LiveStore::initialize(&*store, "main/").unwrap();
    let access = LiveStore::open(store.clone(), "main/").unwrap().access();
    let watch = Arc::new(Watch {
        relay: None,
        access,
        running: Mutex::new(Vec::new()),
    });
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
    let watch = Arc::new(Watch {
        relay: None,
        access: LiveStore::open(store.clone(), "main/").unwrap().access(),
        running: Mutex::default(),
    });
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
