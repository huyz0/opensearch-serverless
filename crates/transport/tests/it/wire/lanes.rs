//! A lane: actions served by workers and a queue of their own, so a full
//! lane refuses its own actions alone and other actions are still served.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use oss_transport::client::{CallError, Client};
use oss_transport::server::Lane;

use crate::wire::support::*;

#[test]
fn a_full_lane_refuses_its_actions_and_the_shared_workers_still_serve() {
    let budget = budget();
    let barrier = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let mut config = config();
    config.workers = 1;
    config.queue = 1;
    config.lanes = vec![Lane {
        actions: vec!["test:hold".to_owned()],
        workers: 1,
        queue: 1,
        header: None,
    }];
    let server = serve(
        config,
        &budget,
        handlers(vec![(
            "test:hold",
            Arc::new(Hold(Arc::clone(&barrier), Arc::clone(&started))),
        )]),
    );
    let (client, peer) = one_warm_socket(&server, &budget);
    let spawn = |client: &Arc<Client>| {
        let client = Arc::clone(client);
        let peer = peer.clone();
        thread::spawn(move || {
            client
                .call(&peer, call("test:hold", false, 10_000), |_| Ok(()))
                .map(|_| ())
        })
    };
    // The lane's worker runs one and its queue holds one.
    let running = spawn(&client);
    assert!(eventually(|| started.load(Ordering::SeqCst) == 1));
    let queued = spawn(&client);
    assert!(eventually(|| server.in_flight() == 2));
    // The shared worker, with one queue slot, still answers others.
    for _ in 0..3 {
        assert_eq!(echo(&client, &peer, b"hi", false).unwrap(), b"hi");
    }
    match client.call(&peer, call("test:hold", false, 5_000), |_| Ok(())) {
        Err(CallError::Remote(e)) => assert_eq!(e.http_status(), 429),
        other => panic!("{other:?}"),
    }
    barrier.wait();
    running.join().unwrap().unwrap();
    barrier.wait();
    queued.join().unwrap().unwrap();
    assert!(eventually(|| server.in_flight() == 0));
}

// A Java peer's handshake runs on its network thread (`ThreadPool.Names.SAME`):
// held workers never refuse a new channel.
#[test]
fn a_new_channel_is_handshaken_while_the_shared_workers_are_full() {
    let budget = budget();
    let barrier = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let mut config = config();
    config.workers = 1;
    config.queue = 1;
    config.lanes = vec![Lane {
        actions: vec!["test:echo".to_owned()],
        workers: 1,
        queue: 1,
        header: None,
    }];
    let server = serve(
        config,
        &budget,
        handlers(vec![(
            "test:hold",
            Arc::new(Hold(Arc::clone(&barrier), Arc::clone(&started))),
        )]),
    );
    let (client, peer) = one_warm_socket(&server, &budget);
    let spawn = || {
        let client = Arc::clone(&client);
        let peer = peer.clone();
        thread::spawn(move || {
            client
                .call(&peer, call("test:hold", false, 10_000), |_| Ok(()))
                .map(|_| ())
        })
    };
    let running = spawn();
    assert!(eventually(|| started.load(Ordering::SeqCst) == 1));
    let queued = spawn();
    assert!(eventually(|| server.in_flight() == 2));
    // The shared workers are full: a second client still opens and
    // handshakes a socket of its own, and its call is served by its lane.
    let fresh = Client::new(Default::default(), budget.clone());
    assert_eq!(echo(&fresh, &peer, b"hi", false).unwrap(), b"hi");
    barrier.wait();
    running.join().unwrap().unwrap();
    barrier.wait();
    queued.join().unwrap().unwrap();
    assert!(eventually(|| server.in_flight() == 0));
}

#[test]
fn an_action_in_two_lanes_or_an_empty_lane_is_refused_at_bind() {
    let budget = budget();
    let lane = |queue: usize| Lane {
        actions: vec!["test:hold".to_owned()],
        workers: 1,
        queue,
        header: None,
    };
    let bulk = || Lane {
        header: Some(("lane".to_owned(), "bulk".to_owned())),
        ..lane(1)
    };
    // The transport handshake has a lane of its own already.
    let handshake = || Lane {
        actions: vec![oss_transport::handshake::TRANSPORT_HANDSHAKE_ACTION.to_owned()],
        ..lane(1)
    };
    for lanes in [
        vec![lane(1), lane(1)],
        vec![lane(0)],
        vec![bulk(), bulk()],
        vec![handshake()],
    ] {
        let mut config = config();
        config.lanes = lanes;
        let bound = oss_transport::server::Server::bind(
            "127.0.0.1:0".parse().unwrap(),
            config,
            budget.clone(),
            handlers(vec![]),
        );
        assert_eq!(bound.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }
}

/// Records how long each request waited, then sleeps.
struct Waited(
    std::sync::Mutex<Vec<std::time::Duration>>,
    std::time::Duration,
);

impl oss_transport::server::Handler for Waited {
    fn handle(
        &self,
        _: &oss_transport::server::Request<'_>,
        _: &mut oss_transport::stream::Output<'_>,
    ) -> Result<(), oss_transport::exception::RemoteException> {
        self.0.lock().unwrap().push(oss_transport::server::waited());
        thread::sleep(self.1);
        Ok(())
    }
}

// docs/specs/ebs-recopy-time AC-2: a handler learns how long its request
// waited in the lane's queue.
#[test]
fn a_handler_learns_how_long_its_request_waited_for_a_worker() {
    let budget = budget();
    let mut config = config();
    config.lanes = vec![Lane {
        actions: vec!["test:waited".to_owned()],
        workers: 1,
        queue: 4,
        header: None,
    }];
    let handler = Arc::new(Waited(
        std::sync::Mutex::new(Vec::new()),
        std::time::Duration::from_millis(300),
    ));
    let server = serve(
        config,
        &budget,
        handlers(vec![("test:waited", Arc::clone(&handler) as _)]),
    );
    let (client, peer) = one_warm_socket(&server, &budget);
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let (client, peer) = (Arc::clone(&client), peer.clone());
            let call = thread::spawn(move || {
                client
                    .call(&peer, call("test:waited", false, 10_000), |_| Ok(()))
                    .map(|_| ())
            });
            thread::sleep(std::time::Duration::from_millis(50));
            call
        })
        .collect();
    for call in calls {
        call.join().unwrap().unwrap();
    }
    let mut waited = handler.0.lock().unwrap().clone();
    waited.sort();
    assert_eq!(waited.len(), 2);
    assert!(
        waited[0] < std::time::Duration::from_millis(100),
        "{waited:?}"
    );
    // Behind the first one's 300 ms, sent 50 ms after it.
    assert!(
        waited[1] >= std::time::Duration::from_millis(150),
        "{waited:?}"
    );
    assert_eq!(oss_transport::server::waited(), std::time::Duration::ZERO);
}

/// Counts each request, then holds it until let go.
struct Held(
    Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    Arc<AtomicUsize>,
);

impl oss_transport::server::Handler for Held {
    fn handle(
        &self,
        _: &oss_transport::server::Request<'_>,
        _: &mut oss_transport::stream::Output<'_>,
    ) -> Result<(), oss_transport::exception::RemoteException> {
        self.1.fetch_add(1, Ordering::SeqCst);
        let (open, wake) = &*self.0;
        let mut open = open.lock().unwrap();
        while !*open {
            open = wake.wait(open).unwrap();
        }
        Ok(())
    }
}

// docs/specs/ebs-recopy-time AC-5: a lane taking an action's requests that
// carry a header leaves its other requests to the action's own lane, so a
// full lane of either kind does not stop the other.
#[test]
fn a_header_lane_takes_its_requests_while_the_actions_own_lane_is_full() {
    let budget = budget();
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let started = Arc::new(AtomicUsize::new(0));
    let mut config = config();
    let lane = |header: Option<(String, String)>| Lane {
        actions: vec!["test:hold".to_owned()],
        workers: 1,
        queue: 1,
        header,
    };
    config.lanes = vec![
        lane(None),
        lane(Some(("lane".to_owned(), "bulk".to_owned()))),
    ];
    let server = serve(
        config,
        &budget,
        handlers(vec![(
            "test:hold",
            Arc::new(Held(Arc::clone(&gate), Arc::clone(&started))),
        )]),
    );
    let (client, peer) = one_warm_socket(&server, &budget);
    let headers: &'static [(String, String)] =
        Box::leak(vec![("lane".to_owned(), "bulk".to_owned())].into_boxed_slice());
    let spawn = |bulk: bool| {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        thread::spawn(move || {
            let mut call = call("test:hold", false, 10_000);
            if bulk {
                call.headers = headers;
            }
            client.call(&peer, call, |_| Ok(())).map(|_| ())
        })
    };
    // The action's own lane: one running, then one queued (sent only once
    // the first runs, so the queue's one slot is free for it).
    let first = spawn(false);
    assert!(eventually(|| started.load(Ordering::SeqCst) == 1));
    let plain = [first, spawn(false)];
    assert!(eventually(
        || started.load(Ordering::SeqCst) == 1 && server.in_flight() == 2
    ));
    // A request with the header still starts at once on its own lane.
    let bulk = spawn(true);
    assert!(eventually(|| started.load(Ordering::SeqCst) == 2));
    // The action's own lane is still full.
    match client.call(&peer, call("test:hold", false, 5_000), |_| Ok(())) {
        Err(CallError::Remote(e)) => assert_eq!(e.http_status(), 429),
        other => panic!("{other:?}"),
    }
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    for call in plain.into_iter().chain([bulk]) {
        call.join().unwrap().unwrap();
    }
    assert_eq!(started.load(Ordering::SeqCst), 3);
}
