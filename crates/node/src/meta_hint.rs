//! A node that changed what its peers poll tells them
//! (`internal:serverless/meta/changed`), and a peer reads it again now.
//!
//! One mechanism for the core and for plugins: a hint names a topic, a string
//! such as `core/cluster-settings` or `<plugin>/<what>`, and each component
//! registers the read for its topic with [`Topics::register`]. A new topic is
//! a registration, not a message. A hint is advisory: a peer that misses it,
//! or has no such topic, reads at its next poll. Nothing here reads or writes
//! the store: the registered reads are the polls' own, so a hint adds no
//! request that scales with anything, and a topic's reads run at most once a
//! second.

mod digest;
mod relay;
mod send;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_transport::actions::meta::{CHANGED_ACTION, ChangedRequest};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

pub use digest::{DigestHandler, Generation, Prober};
pub use relay::{FANOUT, HOPS, ORIGIN_FANOUT, Relay, RelaySlot, Seen};
pub use send::Hinter;

/// How long one hint waits for its answer.
pub const SEND_TIMEOUT: Duration = Duration::from_millis(500);

/// The fewest a node waits between two reads a hint asked for.
pub const HINT_GAP: Duration = Duration::from_secs(1);

/// What a node does to read one kind of state again.
pub type Reread = Arc<dyn Fn() + Send + Sync>;

/// A read the node wires after its handler exists: nothing until set.
#[derive(Default)]
pub struct Slot(Mutex<Option<Reread>>);

impl Slot {
    /// What the slot runs from now on.
    pub fn set(&self, reread: Reread) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(reread);
    }

    /// Runs what was set, if anything.
    pub fn run(&self) {
        let reread = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(reread) = reread {
            reread();
        }
    }
}

/// Counts the schedule hints a node has had; each scheduler loop compares it
/// with the count it last saw.
#[derive(Default)]
pub struct Epoch(std::sync::atomic::AtomicU64);

impl Epoch {
    /// One more hint.
    pub fn bump(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a hint came since `seen`, which is then brought up to date.
    pub fn moved(&self, seen: &mut u64) -> bool {
        let now = self.0.load(std::sync::atomic::Ordering::SeqCst);
        std::mem::replace(seen, now) != now
    }
}

struct Window {
    last: Option<Instant>,
    waiting: bool,
}

/// Runs a read at most once a gap: the first now, the rest as one read when
/// the gap ends.
pub(crate) struct Coalesce {
    gap: Duration,
    reread: Reread,
    window: Arc<Mutex<Window>>,
}

impl Coalesce {
    pub(crate) fn new(gap: Duration, reread: Reread) -> Self {
        Self {
            gap,
            reread,
            window: Arc::new(Mutex::new(Window {
                last: None,
                waiting: false,
            })),
        }
    }

    /// Reads now, or queues the one read the gap allows.
    pub(crate) fn fire(&self) {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let wait = window
            .last
            .map(|at| self.gap.saturating_sub(now.duration_since(at)))
            .filter(|wait| !wait.is_zero());
        let Some(wait) = wait else {
            window.last = Some(now);
            drop(window);
            (self.reread)();
            return;
        };
        if window.waiting {
            return;
        }
        window.waiting = true;
        let reread = Arc::clone(&self.reread);
        let shared = Arc::clone(&self.window);
        let spawned = std::thread::Builder::new()
            .name("meta-hint-read".to_owned())
            .spawn(move || {
                std::thread::sleep(wait);
                reread();
                let mut window = shared.lock().unwrap_or_else(PoisonError::into_inner);
                window.last = Some(Instant::now());
                window.waiting = false;
            });
        if spawned.is_err() {
            window.waiting = false;
        }
    }
}

/// The most topics a node holds, and the most it queues to send.
pub const MAX_TOPICS: usize = 64;

/// The reads by topic: what a node does when a peer, or this node, names a
/// topic as changed.
#[derive(Clone, Default)]
pub struct Topics(
    Arc<Mutex<HashMap<String, Arc<Coalesce>>>>,
    // The generation each tracked topic has applied: see `digest`.
    Arc<Mutex<HashMap<String, digest::Generation>>>,
);

impl std::fmt::Debug for Topics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner).len();
        write!(f, "Topics({held})")
    }
}

impl Topics {
    /// Registers the read for `topic`, run at most once a `gap`; replaces an
    /// earlier read of the topic. Refused (`false`) past [`MAX_TOPICS`] or
    /// for a name the wire cannot carry.
    pub fn register(&self, topic: &str, gap: Duration, reread: Reread) -> bool {
        if topic.is_empty() || topic.len() > oss_transport::actions::meta::MAX_TOPIC_BYTES {
            return false;
        }
        let mut topics = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if topics.len() >= MAX_TOPICS && !topics.contains_key(topic) {
            return false;
        }
        // ALLOC: one topic name, once, at most MAX_TOPICS of them.
        topics.insert(topic.to_owned(), Arc::new(Coalesce::new(gap, reread)));
        true
    }

    /// Runs the read registered for `topic`; whether there was one.
    pub fn apply(&self, topic: &str) -> bool {
        let read = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(topic)
            .cloned();
        read.is_some_and(|read| {
            read.fire();
            true
        })
    }
}

/// Answers the hint on every node: a hint not seen before is read, and passed
/// on while it has hops left.
pub struct HintHandler {
    topics: Topics,
    seen: Arc<Seen>,
    relay: Arc<RelaySlot>,
}

impl HintHandler {
    /// The action it answers.
    pub const ACTION: &'static str = CHANGED_ACTION;

    /// A handler over `topics` that reads and does not pass on.
    pub fn new(topics: Topics) -> Self {
        Self::relaying(topics, Arc::default(), Arc::default())
    }

    /// A handler that remembers the hints in `seen` (shared with the node's
    /// own hinter, so a hint it made is dropped when it returns) and passes
    /// them on through `relay` once that is set.
    pub fn relaying(topics: Topics, seen: Arc<Seen>, relay: Arc<RelaySlot>) -> Self {
        Self {
            topics,
            seen,
            relay,
        }
    }
}

impl Handler for HintHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let hint = ChangedRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed change hint", "BAD_REQUEST"))?;
        // A hint with no id is a single message from an older node.
        let fresh = hint.id == 0 || self.seen.first(&hint.topic, hint.id);
        let known = if fresh {
            self.topics.apply(&hint.topic)
        } else {
            true
        };
        if fresh && hint.id != 0 && hint.ttl > 0 {
            self.relay
                .pass_on(&hint.topic, hint.id, hint.ttl.saturating_sub(1));
        }
        out.bool(known)
            .map_err(|_| RemoteException::status("change hint answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_transport::frame::VariableHeader;
    use oss_transport::version::WireVersion;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counter() -> (Arc<AtomicUsize>, Reread) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&n);
        (
            n,
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }),
        )
    }

    fn ask(handler: &HintHandler, message: &[u8]) -> Result<bool, RemoteException> {
        let variable = VariableHeader::default();
        let request = Request {
            action: HintHandler::ACTION,
            variable: &variable,
            message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler.handle(&request, &mut Output::new(&mut sink, 8))?;
        Ok(Input::new(&sink).bool("answer").expect("bool"))
    }

    fn hint(topic: &str) -> Vec<u8> {
        let mut message = Vec::new();
        ChangedRequest {
            topic: topic.to_owned(),
            id: 0,
            ttl: 0,
        }
        .write(&mut Output::new(&mut message, 256))
        .expect("write");
        message
    }

    #[test]
    fn a_slot_runs_nothing_until_set_and_an_epoch_reports_each_bump_once() {
        let slot = Slot::default();
        slot.run();
        let (n, reread) = counter();
        slot.set(reread);
        slot.run();
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let epoch = Epoch::default();
        let mut seen = 0;
        assert!(!epoch.moved(&mut seen));
        epoch.bump();
        epoch.bump();
        assert!(epoch.moved(&mut seen));
        assert!(!epoch.moved(&mut seen));
    }

    #[test]
    fn a_topic_runs_its_own_read_and_an_unknown_one_runs_none() {
        let topics = Topics::default();
        let (core, a) = counter();
        let (plugin, b) = counter();
        assert!(topics.register("core/x", Duration::ZERO, a));
        assert!(topics.register("alerting/monitors", Duration::ZERO, b));
        let handler = HintHandler::new(topics);
        assert!(ask(&handler, &hint("core/x")).expect("ok"));
        assert_eq!(core.load(Ordering::SeqCst), 1);
        assert_eq!(plugin.load(Ordering::SeqCst), 0);
        assert!(ask(&handler, &hint("alerting/monitors")).expect("ok"));
        assert_eq!(plugin.load(Ordering::SeqCst), 1);
        assert!(!ask(&handler, &hint("nobody/home")).expect("ok"));
    }

    #[test]
    fn hints_inside_the_gap_cost_one_read_now_and_one_when_it_ends() {
        let topics = Topics::default();
        let (n, reread) = counter();
        // A gap long enough that twenty asks land inside it on a loaded
        // runner: at 150 ms one ask came after it and cost a second read.
        topics.register("t", Duration::from_secs(2), reread);
        let handler = HintHandler::new(topics);
        for _ in 0..20 {
            ask(&handler, &hint("t")).expect("ok");
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while n.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    struct Passed(Mutex<Vec<(String, u64, u8)>>);

    impl Relay for Passed {
        fn pass_on(&self, topic: &str, id: u64, ttl: u8) {
            self.0.lock().unwrap().push((topic.to_owned(), id, ttl));
        }
    }

    fn named(topic: &str, id: u64, ttl: u8) -> Vec<u8> {
        let mut message = Vec::new();
        ChangedRequest {
            topic: topic.to_owned(),
            id,
            ttl,
        }
        .write(&mut Output::new(&mut message, 256))
        .expect("write");
        message
    }

    fn relaying() -> (HintHandler, Arc<AtomicUsize>, Arc<Passed>) {
        let topics = Topics::default();
        let (n, reread) = counter();
        topics.register("t", Duration::ZERO, reread);
        let passed = Arc::new(Passed(Mutex::new(Vec::new())));
        let slot = Arc::new(RelaySlot::default());
        slot.set(Arc::clone(&passed) as Arc<dyn Relay>);
        let handler = HintHandler::relaying(topics, Arc::default(), slot);
        (handler, n, passed)
    }

    #[test]
    fn a_new_hint_is_read_and_passed_on_with_one_hop_less() {
        let (handler, n, passed) = relaying();
        assert!(ask(&handler, &named("t", 9, 3)).expect("ok"));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert_eq!(*passed.0.lock().unwrap(), [("t".to_owned(), 9, 2)]);
    }

    #[test]
    fn a_hint_seen_before_is_neither_read_nor_passed_on_again() {
        let (handler, n, passed) = relaying();
        for _ in 0..5 {
            assert!(ask(&handler, &named("t", 9, 3)).expect("ok"));
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert_eq!(passed.0.lock().unwrap().len(), 1);
        // The same id on another topic is another hint.
        ask(&handler, &named("u", 9, 3)).expect("ok");
        assert_eq!(passed.0.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_hint_with_no_hops_or_no_id_is_read_and_ends_there() {
        let (handler, n, passed) = relaying();
        ask(&handler, &named("t", 9, 0)).expect("ok");
        ask(&handler, &named("t", 0, 5)).expect("ok");
        ask(&handler, &named("t", 0, 5)).expect("ok");
        assert_eq!(n.load(Ordering::SeqCst), 3, "an id of 0 is never dropped");
        assert!(passed.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_topic_this_node_does_not_hold_is_still_passed_on() {
        let (handler, n, passed) = relaying();
        assert!(!ask(&handler, &named("nobody", 4, 2)).expect("ok"));
        assert_eq!(n.load(Ordering::SeqCst), 0);
        assert_eq!(passed.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_malformed_hint_is_refused_without_a_read() {
        let topics = Topics::default();
        let (n, reread) = counter();
        topics.register("t", Duration::ZERO, reread);
        let handler = HintHandler::new(topics);
        assert!(ask(&handler, &[9]).is_err());
        assert!(ask(&handler, &[]).is_err());
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn topics_are_bounded_and_a_name_the_wire_cannot_carry_is_refused() {
        let topics = Topics::default();
        let (_, reread) = counter();
        assert!(!topics.register("", Duration::ZERO, Arc::clone(&reread)));
        assert!(!topics.register(&"t".repeat(200), Duration::ZERO, Arc::clone(&reread)));
        for i in 0..MAX_TOPICS {
            assert!(topics.register(&format!("t{i}"), Duration::ZERO, Arc::clone(&reread)));
        }
        assert!(!topics.register("one-more", Duration::ZERO, Arc::clone(&reread)));
        // A topic already held may be replaced at the bound.
        assert!(topics.register("t0", Duration::ZERO, reread));
    }
}
