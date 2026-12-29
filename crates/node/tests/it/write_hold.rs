//! docs/specs/write-hold-during-takeover: a write forwarded to an owner that
//! is gone waits for the shard's new owner when `serverless.write.hold_millis`
//! allows, and fails at once when it does not.

use crate::proactive_support as support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_node::writer::Routes;
use oss_rest::Exception;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use support::*;

/// Routes that name `peer` as owner until `named` asks have passed, then this
/// node, and answer every forward to the peer with `kind` and `reason`.
struct Dying {
    inner: oss_node::descriptor_routes::DescriptorRoutes,
    peer: &'static str,
    named: usize,
    asked: AtomicUsize,
    sent: Mutex<Vec<String>>,
    kind: &'static str,
    reason: &'static str,
    /// Where placement names without the peer; this node when none.
    without: Option<&'static str>,
}

impl Routes for Dying {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.inner.index(name)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        if self.asked.fetch_add(1, Ordering::Relaxed) < self.named {
            Owner::Node(self.peer.to_owned())
        } else {
            Owner::Local
        }
    }

    fn owner_without(&self, _: &IndexInfo, _: u32, _: &str) -> Owner {
        self.without
            .map_or(Owner::Local, |node| Owner::Node(node.to_owned()))
    }

    fn forward(&self, node: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        self.sent.lock().expect("lock").push(node.to_owned());
        group
            .iter()
            .map(|_| ItemResult::Failed {
                status: 503,
                error: Exception::new(self.kind, self.reason),
            })
            .collect()
    }
}

const REFUSED: &str = "the forward failed: Refused [serverless:refused]";

fn run(
    window: Option<&str>,
    named: usize,
    kind: &'static str,
    reason: &'static str,
) -> (ItemResult, Arc<Dying>, Duration) {
    run_placed(window, named, (kind, reason), None)
}

/// As [`run`], placement naming `without` when the peer is left out.
fn run_placed(
    window: Option<&str>,
    named: usize,
    failed: (&'static str, &'static str),
    without: Option<&'static str>,
) -> (ItemResult, Arc<Dying>, Duration) {
    run_from(("peer", true), window, named, failed, without)
}

/// As [`run_placed`], the dying owner named `peer`; this node judges leases
/// and head claims an hour on when `later`.
fn run_from(
    (peer, later): (&'static str, bool),
    window: Option<&str>,
    named: usize,
    (kind, reason): (&'static str, &'static str),
    without: Option<&'static str>,
) -> (ItemResult, Arc<Dying>, Duration) {
    let c = cluster();
    let one = first_writer(&c);
    let calls = Arc::new(AtomicUsize::new(0));
    let take = takeover(&c, &one, &calls);
    let routes = Arc::new(Dying {
        inner: oss_node::descriptor_routes::DescriptorRoutes::new(
            oss_meta::DescriptorStore::new(c.store.clone(), "", oss_meta::DeleteMode::Tombstone)
                .expect("names"),
            1 << 16,
        ),
        peer,
        named,
        asked: AtomicUsize::new(0),
        sent: Mutex::new(Vec::new()),
        kind,
        reason,
        without,
    });
    let kept = Arc::clone(&routes);
    let two = node_routed(&c, "node-2", 2, later, Some(take), move |_| kept);
    if let Some(window) = window {
        let settings =
            BTreeMap::from([("serverless.write.hold_millis".to_owned(), window.to_owned())]);
        two.role.apply_hold(&settings).expect("window");
    }
    let started = Instant::now();
    let result = write(&two.role, "x");
    (result, routes, started.elapsed())
}

// AC-1
#[test]
fn with_no_window_a_group_that_reached_no_one_fails_at_once() {
    let (result, routes, took) = run(None, usize::MAX, "unavailable_shards_exception", REFUSED);
    assert!(
        matches!(result, ItemResult::Failed { status: 503, .. }),
        "{result:?}"
    );
    assert_eq!(*routes.sent.lock().expect("lock"), ["peer"], "asked once");
    assert!(took < Duration::from_millis(200), "{took:?}");
}

// AC-2
#[test]
fn with_a_window_a_group_that_reached_no_one_waits_for_the_new_owner() {
    let (result, routes, took) = run(Some("10000"), 3, "unavailable_shards_exception", REFUSED);
    assert!(matches!(result, ItemResult::Written { .. }), "{result:?}");
    assert_eq!(
        *routes.sent.lock().expect("lock"),
        ["peer", "peer", "peer"],
        "placed again each time the owner was still the peer"
    );
    assert!(
        took >= Duration::from_millis(750),
        "paused between: {took:?}"
    );
}

// docs/specs/host-loss-writes AC-2: an owner whose host did not answer
// before anything was sent (a lost host gives no refusal) is held as a
// refused one is.
#[test]
fn a_group_whose_owner_was_unreached_waits_for_the_new_owner() {
    let unreached = "the forward failed: Unreached [serverless:unreached]";
    let (result, routes, _) = run(Some("10000"), 2, "unavailable_shards_exception", unreached);
    assert!(matches!(result, ItemResult::Written { .. }), "{result:?}");
    assert_eq!(*routes.sent.lock().expect("lock"), ["peer", "peer"]);
}

// docs/specs/host-loss-writes AC-9: an owner whose lease ran out by this
// node's clock is not marked departed, so the view can still place the shard
// on it. The group goes where placement names without it, not to this node:
// taken here, the shard would sit away from the next owner its readers tell
// (docs/specs/reader-held-shards AC-7). With placement naming this node, it
// is taken here, and so it is when the next owner is gone too.
#[test]
fn a_group_whose_owner_lapsed_goes_where_placement_names_without_it() {
    let lapsed = ("owner_gone_exception", "the owner's lease ran out");
    // The next owner answers as gone too (a stopped zone): taken here.
    let (result, routes, _) = run_placed(None, usize::MAX, lapsed, Some("next"));
    assert!(matches!(result, ItemResult::Written { .. }), "{result:?}");
    assert_eq!(*routes.sent.lock().expect("lock"), ["peer", "next"]);
    let (result, routes, _) = run_placed(None, usize::MAX, lapsed, None);
    assert!(matches!(result, ItemResult::Written { .. }), "{result:?}");
    assert_eq!(*routes.sent.lock().expect("lock"), ["peer"], "taken here");
}

// AC-17: placement names this node while the head still names the owner
// that refused (its lease has not run out where the head is read). The take
// is refused for that owner: no answer yet, so the group waits on, reading
// the head again, until the window ends.
#[test]
fn a_take_refused_for_the_owner_that_refused_waits_out_the_window() {
    let refused = ("unavailable_shards_exception", REFUSED);
    let (result, routes, took) = run_from(("node-1", false), Some("900"), 1, refused, None);
    assert!(
        matches!(result, ItemResult::Failed { status: 503, .. }),
        "{result:?}"
    );
    assert_eq!(*routes.sent.lock().expect("lock"), ["node-1"], "sent once");
    assert!(routes.asked.load(Ordering::Relaxed) >= 3, "placed again");
    assert!(took >= Duration::from_millis(900), "held: {took:?}");
}

// AC-12
#[test]
fn a_held_group_stops_waiting_once_the_client_has_gone() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let client = std::net::TcpStream::connect(listener.local_addr().expect("addr")).expect("up");
    let (server, _) = listener.accept().expect("accepts");
    let _noted = oss_rest::peer::enter(&server);
    drop(client);
    std::thread::sleep(Duration::from_millis(50));
    let (result, routes, took) = run(
        Some("10000"),
        usize::MAX,
        "unavailable_shards_exception",
        REFUSED,
    );
    assert!(
        matches!(result, ItemResult::Failed { status: 503, .. }),
        "{result:?}"
    );
    assert!(took < Duration::from_millis(500), "{took:?}");
    assert_eq!(*routes.sent.lock().expect("lock"), ["peer"], "asked once");
}

// AC-3
#[test]
fn a_window_that_ends_fails_the_group_within_the_window_and_one_pause() {
    let (result, routes, took) = run(
        Some("600"),
        usize::MAX,
        "unavailable_shards_exception",
        REFUSED,
    );
    assert!(
        matches!(result, ItemResult::Failed { status: 503, .. }),
        "{result:?}"
    );
    assert!(routes.sent.lock().expect("lock").len() >= 2);
    assert!(took >= Duration::from_millis(600), "{took:?}");
    assert!(took < Duration::from_millis(1_400), "{took:?}");
}

// AC-5
#[test]
fn a_failure_that_may_have_been_applied_is_never_sent_again() {
    let (result, routes, took) = run(
        Some("10000"),
        usize::MAX,
        "unavailable_shards_exception",
        "the forward failed: Timeout",
    );
    assert!(
        matches!(result, ItemResult::Failed { status: 503, .. }),
        "{result:?}"
    );
    assert_eq!(*routes.sent.lock().expect("lock"), ["peer"], "asked once");
    assert!(took < Duration::from_millis(500), "{took:?}");
}

// AC-8
#[test]
fn a_node_holds_no_more_groups_than_its_cap_and_fails_the_rest_at_once() {
    let c = cluster();
    let one = first_writer(&c);
    let calls = Arc::new(AtomicUsize::new(0));
    let take = takeover(&c, &one, &calls);
    let routes = Arc::new(Dying {
        inner: oss_node::descriptor_routes::DescriptorRoutes::new(
            oss_meta::DescriptorStore::new(c.store.clone(), "", oss_meta::DeleteMode::Tombstone)
                .expect("names"),
            1 << 16,
        ),
        peer: "peer",
        named: usize::MAX,
        asked: AtomicUsize::new(0),
        sent: Mutex::new(Vec::new()),
        kind: "unavailable_shards_exception",
        reason: REFUSED,
        without: None,
    });
    let kept = Arc::clone(&routes);
    let two = node_routed(&c, "node-2", 2, true, Some(take), move |_| kept);
    let settings = BTreeMap::from([
        ("serverless.write.hold_millis".to_owned(), "1500".to_owned()),
        (
            "serverless.write.hold_max_groups".to_owned(),
            "1".to_owned(),
        ),
    ]);
    two.role.apply_hold(&settings).expect("settings");
    let role = &two.role;
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let started = Instant::now();
            (write(role, "a"), started.elapsed())
        });
        // The first group is holding before the second arrives.
        std::thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let second = (write(role, "b"), started.elapsed());
        (first.join().expect("first"), second)
    });
    assert!(matches!(first.0, ItemResult::Failed { status: 503, .. }));
    assert!(
        first.1 >= Duration::from_millis(1_500),
        "held: {:?}",
        first.1
    );
    assert!(matches!(second.0, ItemResult::Failed { status: 503, .. }));
    assert!(
        second.1 < Duration::from_millis(300),
        "failed at once: {:?}",
        second.1
    );
}
