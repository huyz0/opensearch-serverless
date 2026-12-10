//! A lane: actions served by workers and a queue of their own, so a full
//! lane refuses its own actions alone and other actions are still served.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::server::Lane;

use crate::support::*;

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
    }];
    let server = serve(
        config,
        &budget,
        handlers(vec![(
            "test:hold",
            Arc::new(Hold(Arc::clone(&barrier), Arc::clone(&started))),
        )]),
    );
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let peer = peer(&server);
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

#[test]
fn an_action_in_two_lanes_or_an_empty_lane_is_refused_at_bind() {
    let budget = budget();
    let lane = |queue: usize| Lane {
        actions: vec!["test:hold".to_owned()],
        workers: 1,
        queue,
    };
    for lanes in [vec![lane(1), lane(1)], vec![lane(0)]] {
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
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let peer = peer(&server);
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
