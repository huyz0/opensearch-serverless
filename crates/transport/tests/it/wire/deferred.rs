//! Answers sent after the handler returned: the worker goes on to the next
//! request, a dropped answer fails its call, and a stopping server does not
//! wait for answers held for later.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Defer, Handler, Later, Request};
use oss_transport::stream::{Output, TaskId};
use oss_transport::traffic::Traffic;

use crate::wire::support::*;

/// Hands every request's answer to the test, to send or drop.
struct Park(Mutex<Sender<Later>>);

impl Handler for Park {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        Err(RemoteException::status("not deferred", "BAD_REQUEST"))
    }

    fn handle_or_defer(
        &self,
        _: &Request<'_>,
        _: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        let later = defer
            .take()
            .ok_or_else(|| RemoteException::rejected("no answer left to defer"))?;
        assert!(defer.take().is_none(), "one answer a request");
        self.0.lock().unwrap().send(later).unwrap();
        // Ignored: the answer was taken.
        Err(RemoteException::status("ignored", "BAD_REQUEST"))
    }
}

fn parked() -> (Arc<dyn Handler>, Receiver<Later>) {
    let (send, receive) = channel();
    (Arc::new(Park(Mutex::new(send))), receive)
}

fn call_park(client: &Client, peer: &oss_transport::client::PeerId) -> Result<Vec<u8>, CallError> {
    client
        .call(peer, call("test:park", false, 5_000), |o| {
            TaskId::EMPTY.write(o)
        })
        .map(|a| a.message().to_vec())
}

#[test]
fn a_deferred_answer_frees_the_worker_and_arrives_from_another_thread() {
    let budget = budget();
    let (park, parked) = parked();
    let mut config = config();
    config.workers = 1;
    let server = serve(config, &budget, handlers(vec![("test:park", park)]));
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let peer = peer(&server);
    let waiting = {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        thread::spawn(move || call_park(&client, &peer))
    };
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(server.deferred(), 1);
    // The only worker is free: a second request is answered while the
    // first still waits.
    assert_eq!(echo(&client, &peer, b"next", false).unwrap(), b"next");
    assert!(!waiting.is_finished());
    thread::spawn(move || later.answer(b"done")).join().unwrap();
    assert_eq!(waiting.join().unwrap().unwrap(), b"done");
    assert!(eventually(|| server.deferred() == 0));
}

#[test]
fn a_dropped_answer_fails_its_call_at_once() {
    let budget = budget();
    let (park, parked) = parked();
    let server = serve(config(), &budget, handlers(vec![("test:park", park)]));
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let peer = peer(&server);
    let waiting = {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        thread::spawn(move || call_park(&client, &peer))
    };
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    let began = Instant::now();
    drop(later);
    let failure = remote(waiting.join().unwrap());
    assert!(format!("{:?}", failure).contains("dropped"), "{failure:?}");
    assert!(
        began.elapsed() < Duration::from_secs(4),
        "not the call's deadline"
    );
    assert!(eventually(|| server.deferred() == 0));
}

#[test]
fn a_failed_answer_reaches_the_caller_and_a_closed_channel_takes_none() {
    let budget = budget();
    let (park, parked) = parked();
    let server = serve(config(), &budget, handlers(vec![("test:park", park)]));
    let peer = peer(&server);
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let waiting = {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        thread::spawn(move || call_park(&client, &peer))
    };
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    later.fail(RemoteException::status("go away", "SERVICE_UNAVAILABLE"));
    assert!(format!("{:?}", remote(waiting.join().unwrap())).contains("go away"));

    // A caller that left: its answer goes nowhere and nothing panics.
    let gone = Client::new(ClientConfig::default(), budget.clone());
    let short = gone.call(&peer, call("test:park", false, 200), |o| {
        TaskId::EMPTY.write(o)
    });
    assert!(short.is_err());
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(gone);
    assert!(eventually(|| server.channels() <= 1));
    later.answer(b"late");
    assert!(eventually(|| server.deferred() == 0));
}

#[test]
fn a_stopping_server_does_not_wait_for_answers_held_for_later() {
    let budget = budget();
    let (park, parked) = parked();
    let server = serve(config(), &budget, handlers(vec![("test:park", park)]));
    let peer = peer(&server);
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let waiting = {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        thread::spawn(move || call_park(&client, &peer))
    };
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(eventually(|| server.in_flight() == 0), "the worker let go");
    let began = Instant::now();
    drop(server);
    assert!(began.elapsed() < Duration::from_secs(1), "no drain wait");
    assert!(waiting.join().unwrap().is_err());
    drop(later);
}

#[test]
fn past_the_bound_no_answer_is_held_for_later() {
    let budget = budget();
    let (park, parked) = parked();
    let mut config = config();
    config.max_deferred = 2;
    let server = serve(config, &budget, handlers(vec![("test:park", park)]));
    let peer = peer(&server);
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let mut waiting = Vec::new();
    let mut held = Vec::new();
    for _ in 0..2 {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        waiting.push(thread::spawn(move || call_park(&client, &peer)));
        held.push(parked.recv_timeout(Duration::from_secs(10)).unwrap());
    }
    assert_eq!(server.deferred(), 2);
    let refused = remote(call_park(&client, &peer));
    assert!(
        format!("{:?}", refused).contains("no answer left"),
        "{refused:?}"
    );
    for later in held {
        later.answer(b"ok");
    }
    for w in waiting {
        assert_eq!(w.join().unwrap().unwrap(), b"ok");
    }
    assert!(eventually(|| server.deferred() == 0));
}

#[test]
fn an_answer_sent_later_is_one_frame() {
    let budget = budget();
    let (park, parked) = parked();
    let traffic = Arc::new(Traffic::default());
    let server = serve(
        config().counting_in(&traffic),
        &budget,
        handlers(vec![("test:park", park)]),
    );
    // One socket, handshaken first: a second one's handshake answer would
    // count as a frame of its own.
    let (client, peer) = one_warm_socket(&server, &budget);
    let waiting = {
        let (client, peer) = (Arc::clone(&client), peer.clone());
        thread::spawn(move || call_park(&client, &peer))
    };
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    let before = traffic.counts().tx_count;
    later.answer(b"once");
    assert_eq!(waiting.join().unwrap().unwrap(), b"once");
    assert_eq!(traffic.counts().tx_count, before + 1, "no second frame");
    // The socket is still in step: the next call is answered as its own.
    assert_eq!(echo(&client, &peer, b"next", false).unwrap(), b"next");
}

#[test]
fn a_guarded_handler_hands_its_answer_on_to_defer() {
    use oss_transport::auth::{Guarded, MAC_HEADER};
    use oss_transport::client::Call;

    use crate::wire::macs::{K1, NOW, auth, clock, holding, secrets};

    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let receiver = Arc::new(auth("node-1/eph-1", &source, &now, 16));
    let (send, parked) = channel();
    let budget = budget();
    let mut map = oss_transport::server::Handlers::new();
    map.insert(
        "test:park".into(),
        Arc::new(Guarded::new(receiver, Park(Mutex::new(send)))),
    );
    let server = serve(config(), &budget, map);
    let client = Arc::new(Client::new(ClientConfig::default(), budget.clone()));
    let peer = peer(&server);
    let mut request = Vec::new();
    TaskId::EMPTY
        .write(&mut Output::new(&mut request, 1024))
        .unwrap();
    let mac = auth("s/1", &source, &now, 16)
        .sign("test:park", &request, "node-1/eph-1", &[])
        .unwrap();
    let waiting = thread::spawn(move || {
        let headers = vec![(MAC_HEADER.to_owned(), mac)];
        let call = Call {
            action: "test:park",
            headers: &headers,
            compress: false,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        client
            .call(&peer, call, |o| o.bytes(&request))
            .map(|a| a.message().to_vec())
    });
    let later = parked.recv_timeout(Duration::from_secs(10)).unwrap();
    later.answer(b"guarded");
    assert_eq!(waiting.join().unwrap().unwrap(), b"guarded");
}

/// Answers only through `handle`, as a handler that never defers does, so
/// the guard's own `handle` runs.
struct Plain<H>(H);

impl<H: Handler> Handler for Plain<H> {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.0.handle(request, out)
    }
}

/// Answers "plain".
struct Answer;

impl Handler for Answer {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        out.bytes(b"plain")
            .map_err(|_| RemoteException::status("answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[test]
fn a_guarded_handler_answers_now_a_signed_request_and_refuses_an_unsigned_one() {
    use oss_transport::auth::{Guarded, MAC_HEADER};
    use oss_transport::client::Call;

    use crate::wire::macs::{K1, NOW, auth, clock, holding, secrets};

    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let receiver = Arc::new(auth("node-1/eph-1", &source, &now, 16));
    let budget = budget();
    let mut map = oss_transport::server::Handlers::new();
    map.insert(
        "test:plain".into(),
        Arc::new(Plain(Guarded::new(receiver, Answer))),
    );
    let server = serve(config(), &budget, map);
    let client = Client::new(ClientConfig::default(), budget.clone());
    let peer = peer(&server);
    let mut request = Vec::new();
    TaskId::EMPTY
        .write(&mut Output::new(&mut request, 1024))
        .unwrap();
    let mac = auth("s/1", &source, &now, 16)
        .sign("test:plain", &request, "node-1/eph-1", &[])
        .unwrap();
    let ask = |headers: &[(String, String)]| {
        let call = Call {
            action: "test:plain",
            headers,
            compress: false,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        client
            .call(&peer, call, |o| o.bytes(&request))
            .map(|a| a.message().to_vec())
    };
    assert_eq!(ask(&[(MAC_HEADER.to_owned(), mac)]).unwrap(), b"plain");
    assert!(ask(&[]).is_err());
}
