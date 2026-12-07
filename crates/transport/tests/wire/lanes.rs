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
