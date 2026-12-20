//! The repair for a hint that did not arrive: each node tells one random peer
//! what it has applied of each tracked topic, the peer answers with its own,
//! and whichever is behind reads.
//!
//! A topic with a generation (the cluster settings register's) is tracked;
//! one without is only ever hinted. A node that was down, was passed over by
//! the relay or sat on the far side of a partition learns of a change within
//! a few probe rounds instead of at a poll, because a probe finds a node that
//! has applied more and the digest spreads like a rumour does. No store
//! request is made: the exchange is one small signed transport call.

use std::net::SocketAddr;
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use oss_transport::actions::meta::{DIGEST_ACTION, Digest, MAX_DIGEST};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::relay::pick;
use super::{SEND_TIMEOUT, Topics};
use crate::push_link::Leases;

/// What a topic has applied: its generation, read when a digest is made.
pub type Generation = Arc<dyn Fn() -> u64 + Send + Sync>;

impl Topics {
    /// Has `topic` tracked by `generation`, which gives the generation this
    /// node has applied of it (0 for none). Refused (`false`) past
    /// [`MAX_DIGEST`] tracked topics or for a name the wire cannot carry.
    pub fn track(&self, topic: &str, generation: Generation) -> bool {
        if topic.is_empty() || topic.len() > oss_transport::actions::meta::MAX_TOPIC_BYTES {
            return false;
        }
        let mut held = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if held.len() >= MAX_DIGEST && !held.contains_key(topic) {
            return false;
        }
        // ALLOC: one topic name, once, at most MAX_DIGEST of them.
        held.insert(topic.to_owned(), generation);
        true
    }

    /// What this node has applied of each tracked topic.
    pub fn digest(&self) -> Digest {
        let held = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: at most MAX_DIGEST entries.
        let entries = held
            .iter()
            .map(|(topic, generation)| (topic.clone(), generation()))
            .collect();
        Digest { entries }
    }

    /// Reads each topic the peer's `digest` has applied more of than this
    /// node has; gives how many.
    pub fn catch_up(&self, digest: &Digest) -> usize {
        let mine = self.digest();
        let behind: Vec<&str> = digest
            .entries
            .iter()
            .filter(|(topic, theirs)| {
                mine.entries
                    .iter()
                    .any(|(t, ours)| t == topic && ours < theirs)
            })
            .map(|(topic, _)| topic.as_str())
            .collect();
        behind.iter().filter(|topic| self.apply(topic)).count()
    }
}

/// Answers a peer's digest with this node's own, reading what the peer has
/// applied more of.
pub struct DigestHandler(Topics);

impl DigestHandler {
    /// The action it answers.
    pub const ACTION: &'static str = DIGEST_ACTION;

    /// A handler over `topics`.
    pub fn new(topics: Topics) -> Self {
        Self(topics)
    }
}

impl Handler for DigestHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let theirs = Digest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed digest", "BAD_REQUEST"))?;
        // Answer with what was applied before this exchange reads anything.
        let mine = self.0.digest();
        self.0.catch_up(&theirs);
        mine.write(out)
            .map_err(|_| RemoteException::status("digest answer", "INTERNAL_SERVER_ERROR"))
    }
}

/// Sends a digest to one random live peer and reads what the answer has
/// applied more of.
pub struct Prober<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
    node_id: String,
    topics: Topics,
}

impl<L: Leases> Prober<L> {
    /// A prober for the node `node_id` over `topics`, finding peers in `leases`.
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        leases: L,
        node_id: &str,
        topics: Topics,
    ) -> Self {
        Self {
            client,
            auth,
            leases,
            // ALLOC: this node's id, once.
            node_id: node_id.to_owned(),
            topics,
        }
    }

    /// One exchange; gives how many topics it made this node read, or `None`
    /// when there was no peer to ask, nothing tracked or no answer.
    pub fn probe(&self) -> Option<usize> {
        let mine = self.topics.digest();
        if mine.entries.is_empty() {
            return None;
        }
        let leases = self.leases.current();
        let lease = *pick(&leases, &self.node_id, 1).first()?;
        let address: SocketAddr = lease.address.parse().ok()?;
        // ALLOC: one digest message, at most MAX_DIGEST entries.
        let mut message = Vec::new();
        mine.write(&mut Output::new(&mut message, 16 * 1024)).ok()?;
        let mac = self.auth.sign(
            DIGEST_ACTION,
            &message,
            &identity(&lease.node_id, &lease.ephemeral_id),
            &[],
        )?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
            // ALLOC: the peer's zone, one short name a call.
            zone: lease.zone().map(std::sync::Arc::from),
        };
        let call = Call {
            action: DIGEST_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT)?,
        };
        let answer = self
            .client
            .call(&peer, call, |out| out.bytes(&message))
            .ok()?;
        let theirs = Digest::read(&mut Input::new(answer.message())).ok()?;
        Some(self.topics.catch_up(&theirs))
    }
}

#[cfg(test)]
// ARITH: the model counts rounds and indexes over a few thousand nodes.
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use oss_transport::frame::VariableHeader;
    use oss_transport::version::WireVersion;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::Duration;

    /// A topic whose generation the test sets, and a count of its reads.
    fn tracked(topics: &Topics, name: &str, at: u64) -> (Arc<AtomicU64>, Arc<AtomicUsize>) {
        let generation = Arc::new(AtomicU64::new(at));
        let reads = Arc::new(AtomicUsize::new(0));
        let g = Arc::clone(&generation);
        assert!(topics.track(name, Arc::new(move || g.load(Ordering::SeqCst))));
        let r = Arc::clone(&reads);
        let applied = Arc::clone(&generation);
        // A read applies the newest generation, as the register's would.
        topics.register(
            name,
            Duration::ZERO,
            Arc::new(move || {
                r.fetch_add(1, Ordering::SeqCst);
                applied.store(u64::MAX / 2, Ordering::SeqCst);
            }),
        );
        (generation, reads)
    }

    fn digest(entries: &[(&str, u64)]) -> Digest {
        Digest {
            entries: entries.iter().map(|(t, g)| ((*t).to_owned(), *g)).collect(),
        }
    }

    #[test]
    fn a_node_reads_exactly_the_topics_a_peer_has_applied_more_of() {
        let topics = Topics::default();
        let (_, a) = tracked(&topics, "a", 5);
        let (_, b) = tracked(&topics, "b", 5);
        let (_, c) = tracked(&topics, "c", 5);
        let read = topics.catch_up(&digest(&[("a", 9), ("b", 5), ("c", 2), ("unknown", 99)]));
        assert_eq!(read, 1);
        assert_eq!(a.load(Ordering::SeqCst), 1, "a peer ahead");
        assert_eq!(b.load(Ordering::SeqCst), 0, "equal");
        assert_eq!(c.load(Ordering::SeqCst), 0, "a peer behind");
    }

    #[test]
    fn a_digest_lists_each_tracked_topic_and_tracking_is_bounded() {
        let topics = Topics::default();
        assert!(topics.digest().entries.is_empty());
        tracked(&topics, "a", 3);
        assert_eq!(topics.digest().entries, [("a".to_owned(), 3)]);
        let nothing: Generation = Arc::new(|| 0);
        assert!(!topics.track("", Arc::clone(&nothing)));
        assert!(!topics.track(&"t".repeat(200), Arc::clone(&nothing)));
        for i in 0..MAX_DIGEST - 1 {
            assert!(topics.track(&format!("t{i}"), Arc::clone(&nothing)));
        }
        assert!(!topics.track("one-more", Arc::clone(&nothing)));
        assert!(topics.track("a", nothing), "a held topic can be replaced");
    }

    /// Plays probe rounds over `n` nodes of which `informed` have applied a
    /// change: each round every node swaps with one random other node and both
    /// end up with it if either had it. Gives the rounds until all have it.
    fn rounds_to_all(n: usize, informed: usize) -> usize {
        let mut has: Vec<bool> = (0..n).map(|i| i < informed).collect();
        let mut rounds = 0;
        while has.iter().any(|h| !h) {
            rounds += 1;
            assert!(rounds < 200, "{n} nodes never converge");
            let before = has.clone();
            for i in 0..n {
                let span = u64::try_from(n - 1).expect("small");
                let step = usize::try_from(super::super::relay::random() % span).expect("small");
                let peer = (i + 1 + step) % n;
                if before[i] || before[peer] {
                    has[i] = true;
                    has[peer] = true;
                }
            }
        }
        rounds
    }

    #[test]
    fn a_change_one_node_has_reaches_all_ten_thousand_in_few_probe_rounds() {
        // The worst case for the push: it reached no one, the poll is not due.
        let alone = rounds_to_all(10_000, 1);
        println!("10,000 nodes, one informed: {alone} probe rounds");
        assert!(alone <= 30, "one informed node: {alone} rounds");
        // The usual case: the relay told all but a few.
        assert!(rounds_to_all(10_000, 9_990) <= 6);
        assert!(rounds_to_all(300, 1) <= 22);
    }

    fn ask(handler: &DigestHandler, message: &[u8]) -> Result<Digest, RemoteException> {
        let variable = VariableHeader::default();
        let request = Request {
            action: DigestHandler::ACTION,
            variable: &variable,
            message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler.handle(&request, &mut Output::new(&mut sink, 1024))?;
        Ok(Digest::read(&mut Input::new(&sink)).expect("digest"))
    }

    #[test]
    fn a_handler_answers_what_it_had_and_then_reads_what_the_peer_has_more_of() {
        let topics = Topics::default();
        let (generation, reads) = tracked(&topics, "a", 4);
        let handler = DigestHandler::new(topics);
        let mut message = Vec::new();
        digest(&[("a", 8)])
            .write(&mut Output::new(&mut message, 256))
            .expect("write");
        let answer = ask(&handler, &message).expect("ok");
        assert_eq!(answer.entries, [("a".to_owned(), 4)], "before the read");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert!(generation.load(Ordering::SeqCst) > 8, "now applied");
        assert!(ask(&handler, &[0xff]).is_err(), "malformed");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }
}
