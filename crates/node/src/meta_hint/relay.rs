//! What lets a hint travel past the node that made it: an id to recognise a
//! hint already handled, a hop budget, and a few random peers to pass it to.
//!
//! A hint that goes to every peer from one node costs that node n messages
//! and reaches no one when it dies mid-send; passed on by each peer that has
//! not seen it, it costs every node about [`FANOUT`] sends and receives, and
//! reaches a cluster of any size in about log(n) hops. A node that passes a
//! hint on once to `k` random peers leaves about `e^-k` of the cluster
//! untold: at 12 that is 6 nodes in a million, which the poll covers.

use std::collections::hash_map::RandomState;
use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use oss_format::NodeLease;

/// The peers a node tells of a hint it got.
pub const FANOUT: usize = 12;

/// The peers the node that made a hint tells: more, since every node it
/// reaches directly starts a branch of its own.
pub const ORIGIN_FANOUT: usize = 24;

/// The hops a new hint may travel: about log(10,000) at a fanout of 12, with
/// room for a hint that lands on nodes that already have it.
pub const HOPS: u8 = 8;

/// A cluster this small is shuffled whole; a larger one is sampled.
const SMALL: usize = 64;

/// The most hints a node remembers having handled.
const SEEN: usize = 4096;

/// What a node does to pass a hint on.
pub trait Relay: Send + Sync {
    /// Tells a few peers of `topic`, with `ttl` hops left.
    fn pass_on(&self, topic: &str, id: u64, ttl: u8);
}

/// The relay a handler uses, set once the node can send.
#[derive(Default)]
pub struct RelaySlot(OnceLock<Arc<dyn Relay>>);

impl RelaySlot {
    /// What the slot passes hints to from now on; the first set stands.
    pub fn set(&self, relay: Arc<dyn Relay>) {
        let _ = self.0.set(relay);
    }

    pub(super) fn pass_on(&self, topic: &str, id: u64, ttl: u8) {
        if let Some(relay) = self.0.get() {
            relay.pass_on(topic, id, ttl);
        }
    }
}

#[derive(Default)]
struct Ring {
    order: VecDeque<u64>,
    held: HashSet<u64>,
}

/// The hints this node has handled, the last [`SEEN`] of them: a hint that
/// comes back by another route is dropped, which ends every loop.
#[derive(Default)]
pub struct Seen(Mutex<Ring>);

impl Seen {
    /// Whether `id` of `topic` is new, remembering it.
    pub fn first(&self, topic: &str, id: u64) -> bool {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        topic.hash(&mut hasher);
        let key = hasher.finish() ^ id.rotate_left(17);
        let mut ring = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !ring.held.insert(key) {
            return false;
        }
        ring.order.push_back(key);
        if ring.order.len() > SEEN
            && let Some(old) = ring.order.pop_front()
        {
            ring.held.remove(&old);
        }
        true
    }
}

/// A random number from the standard library's per-process keys: enough to
/// pick peers and name a hint, nothing to do with secrecy.
pub(super) fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

/// A new hint's id: never zero, which names a hint with no id.
pub(super) fn new_id() -> u64 {
    random() | 1
}

/// Up to `k` live peers other than `me`, chosen at random; every one of them
/// when the cluster is small.
pub(super) fn pick<'a>(leases: &'a [NodeLease], me: &str, k: usize) -> Vec<&'a NodeLease> {
    let live = |l: &&NodeLease| l.node_id != me && !l.revoked;
    if leases.len() <= SMALL {
        // ALLOC: at most SMALL references.
        let mut all: Vec<&NodeLease> = leases.iter().filter(live).collect();
        shuffle_prefix(&mut all, k);
        all.truncate(k);
        return all;
    }
    // ALLOC: at most k references and k tries more.
    let mut chosen: Vec<&NodeLease> = Vec::with_capacity(k);
    let len = leases.len() as u64;
    for _ in 0..k.saturating_mul(8) {
        if chosen.len() >= k {
            break;
        }
        let at = usize::try_from(random().checked_rem(len).unwrap_or(0)).unwrap_or(0);
        let lease = &leases[at];
        if live(&lease) && !chosen.iter().any(|c| c.node_id == lease.node_id) {
            chosen.push(lease);
        }
    }
    chosen
}

/// Puts `k` random members first.
fn shuffle_prefix<T>(items: &mut [T], k: usize) {
    let n = items.len();
    for i in 0..k.min(n) {
        let span = u64::try_from(n.saturating_sub(i)).unwrap_or(1).max(1);
        let step = usize::try_from(random().checked_rem(span).unwrap_or(0)).unwrap_or(0);
        items.swap(i, i.saturating_add(step).min(n.saturating_sub(1)));
    }
}

#[cfg(test)]
// ARITH: the model counts messages and hops over a few thousand nodes.
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    fn lease(id: &str, revoked: bool) -> NodeLease {
        let mut l = NodeLease::new(id, "e", "127.0.0.1:1", i64::MAX);
        l.revoked = revoked;
        l
    }

    #[test]
    fn a_hint_is_new_once_and_the_memory_is_bounded() {
        let seen = Seen::default();
        assert!(seen.first("t", 7));
        assert!(!seen.first("t", 7));
        assert!(seen.first("u", 7), "another topic's hint of the same id");
        for id in 0..(SEEN as u64 + 10) {
            seen.first("t", 100 + id);
        }
        assert!(seen.first("t", 7), "the oldest was forgotten");
        assert!(!seen.first("t", 100 + SEEN as u64 + 9));
    }

    #[test]
    fn a_small_cluster_is_told_whole_and_a_large_one_a_sample_without_repeats() {
        let small: Vec<NodeLease> = (0..10).map(|i| lease(&format!("n{i}"), i == 3)).collect();
        let told = pick(&small, "n0", ORIGIN_FANOUT);
        assert_eq!(told.len(), 8, "every live peer but this node");
        assert!(told.iter().all(|l| l.node_id != "n0" && !l.revoked));
        assert_eq!(pick(&small, "n0", 4).len(), 4);
        let large: Vec<NodeLease> = (0..1000).map(|i| lease(&format!("n{i}"), false)).collect();
        for _ in 0..50 {
            let told = pick(&large, "n5", FANOUT);
            assert_eq!(told.len(), FANOUT);
            let mut names: Vec<&str> = told.iter().map(|l| l.node_id.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), FANOUT);
            assert!(!names.contains(&"n5"));
        }
        assert!(pick(&[], "n0", FANOUT).is_empty());
    }

    /// Plays one hint over `n` nodes: each node that gets it for the first time
    /// passes it on as the handler does; gives (nodes told, messages, hops).
    fn spread(n: usize) -> (usize, usize, u8) {
        let leases: Vec<NodeLease> = (0..n).map(|i| lease(&format!("n{i}"), false)).collect();
        let index = |l: &NodeLease| l.node_id[1..].parse::<usize>().expect("index");
        let mut told = vec![false; n];
        told[0] = true;
        let mut queue = VecDeque::new();
        let mut messages = 0;
        let mut deepest = 0;
        for l in pick(&leases, "n0", ORIGIN_FANOUT) {
            queue.push_back((index(l), HOPS));
            messages += 1;
        }
        while let Some((at, ttl)) = queue.pop_front() {
            if std::mem::replace(&mut told[at], true) {
                continue;
            }
            deepest = deepest.max(HOPS - ttl);
            if ttl == 0 {
                continue;
            }
            for l in pick(&leases, &format!("n{at}"), FANOUT) {
                queue.push_back((index(l), ttl - 1));
                messages += 1;
            }
        }
        (told.iter().filter(|t| **t).count(), messages, deepest)
    }

    #[test]
    fn a_hint_reaches_nearly_every_node_at_every_size_for_a_bounded_number_of_messages() {
        for n in [3, 40, 300, 3000, 10_000] {
            let (told, messages, deepest) = spread(n);
            let missed = n - told;
            assert!(
                missed * 1000 <= n || missed <= 1,
                "{n} nodes: {missed} missed"
            );
            assert!(
                messages <= n * FANOUT + ORIGIN_FANOUT,
                "{n} nodes: {messages} messages"
            );
            assert!(deepest <= HOPS, "{n} nodes took {deepest} hops");
        }
    }

    #[test]
    fn ids_are_never_zero() {
        for _ in 0..1000 {
            assert_ne!(new_id(), 0);
        }
    }
}
