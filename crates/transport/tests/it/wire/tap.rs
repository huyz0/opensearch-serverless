//! docs/specs/ebs-cost-meter AC-2: the client tells its tap of each call's
//! request frame once written and its answer frame once read, with the
//! peer's zone and the action, and the call's result is unchanged.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_transport::client::{CallError, Client, ClientConfig, ExchangeTap, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use crate::wire::support::*;

/// One thing the tap was told: sent or received, zone, action, bytes.
type Entry = (&'static str, Option<String>, String, u64);

/// What the tap was told.
#[derive(Default)]
struct Told(Mutex<Vec<Entry>>);

impl ExchangeTap for Told {
    fn sent(&self, zone: Option<&str>, action: &str, bytes: u64) {
        let entry = ("sent", zone.map(str::to_owned), action.to_owned(), bytes);
        self.0.lock().unwrap().push(entry);
    }

    fn received(&self, zone: Option<&str>, action: &str, bytes: u64) {
        let entry = (
            "received",
            zone.map(str::to_owned),
            action.to_owned(),
            bytes,
        );
        self.0.lock().unwrap().push(entry);
    }
}

/// Answers after a while.
struct Slow;

impl Handler for Slow {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        std::thread::sleep(Duration::from_millis(400));
        out.bytes(b"late")
            .map_err(|_| RemoteException::status("big", "INTERNAL_SERVER_ERROR"))
    }
}

fn tapped() -> (Client, Arc<Told>) {
    let client = Client::new(ClientConfig::default(), budget());
    let told = Arc::new(Told::default());
    assert!(client.set_tap(Arc::clone(&told) as Arc<dyn ExchangeTap>));
    assert!(!client.set_tap(Arc::new(Told::default())), "set once");
    (client, told)
}

// docs/specs/ebs-cost-meter AC-2
#[test]
fn an_answered_call_tells_its_request_and_answer_frames_with_the_peers_zone() {
    let budget = budget();
    let server = serve(config(), &budget, handlers(vec![]));
    let (client, told) = tapped();
    let peer = PeerId {
        zone: Some("b".into()),
        ..peer(&server)
    };
    let payload = vec![9u8; 1_000];
    assert_eq!(echo(&client, &peer, &payload, false).unwrap(), payload);
    let told = told.0.lock().unwrap().clone();
    assert_eq!(told.len(), 2, "{told:?}");
    let (sent, received) = (&told[0], &told[1]);
    assert_eq!(
        (sent.0, sent.1.as_deref(), sent.2.as_str()),
        ("sent", Some("b"), "test:echo")
    );
    assert_eq!(received.0, "received");
    assert_eq!(received.1.as_deref(), Some("b"));
    // Frames: headers around the message, the request's with the action
    // and the task id.
    assert!((1_023..1_200).contains(&sent.3), "{sent:?}");
    assert!((1_023..1_100).contains(&received.3), "{received:?}");
    assert!(sent.3 > received.3, "the request carries the action name");
}

// docs/specs/ebs-cost-meter AC-2
#[test]
fn a_call_failing_before_writing_tells_nothing_and_after_tells_its_request() {
    let (client, told) = tapped();
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let closed = PeerId {
        address,
        ephemeral_id: None,
        zone: Some("b".into()),
    };
    assert!(matches!(
        echo(&client, &closed, b"x", false),
        Err(CallError::Refused)
    ));
    assert!(told.0.lock().unwrap().is_empty(), "nothing was written");
    let budget = budget();
    let slow: Arc<dyn Handler> = Arc::new(Slow);
    let server = serve(config(), &budget, handlers(vec![("test:slow", slow)]));
    let answer = client.call(&peer(&server), call("test:slow", false, 100), |o| {
        oss_transport::stream::TaskId::EMPTY.write(o)
    });
    assert!(matches!(answer, Err(CallError::Timeout)), "{answer:?}");
    let told = told.0.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!((told[0].0, told[0].1.as_deref()), ("sent", None));
}

// docs/specs/ebs-cost-meter AC-10: a loopback call's time with and without
// a tap that counts into one atomic; run with `--ignored --nocapture` in
// release beside the node tap's own timing.
#[test]
#[ignore = "a measurement, not a check"]
fn loopback_calls_with_and_without_a_tap_measured() {
    struct Count(std::sync::atomic::AtomicU64);
    impl ExchangeTap for Count {
        fn sent(&self, _: Option<&str>, _: &str, bytes: u64) {
            self.0
                .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }
        fn received(&self, _: Option<&str>, _: &str, bytes: u64) {
            self.0
                .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let budget = budget();
    let server = serve(config(), &budget, handlers(vec![]));
    let bare = Client::new(ClientConfig::default(), self::budget());
    let counted = Client::new(ClientConfig::default(), self::budget());
    assert!(counted.set_tap(Arc::new(Count(std::sync::atomic::AtomicU64::new(0)))));
    let peer = PeerId {
        zone: Some("b".into()),
        ..peer(&server)
    };
    let payload = vec![1u8; 256];
    let time = |client: &Client| {
        let start = std::time::Instant::now();
        for _ in 0..5_000 {
            echo(client, &peer, &payload, false).unwrap();
        }
        start.elapsed().as_nanos() / 5_000
    };
    // Warm both, then alternate rounds so drift falls on both.
    time(&bare);
    time(&counted);
    let (mut without, mut with) = (Vec::new(), Vec::new());
    for _ in 0..6 {
        without.push(time(&bare));
        with.push(time(&counted));
    }
    without.sort_unstable();
    with.sort_unstable();
    println!(
        "loopback call: {} ns without a tap, {} ns with (medians of 6 rounds of 5000)",
        without[3], with[3]
    );
}
