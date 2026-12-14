//! docs/specs/zone-loss-takeover Z2, AC-5: a write whose owner could not be
//! reached, with nothing sent, waits for the shard's next owner and is placed
//! again on this node's view, for at most the owner-lost wait; a forward that
//! may have been sent is never placed again.

#![allow(clippy::arithmetic_side_effects)] // ARITH: test counts and times are small.

#[path = "proactive_support/mod.rs"]
mod support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_node::writer::Routes;
use oss_rest::Exception;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use support::*;

const NOT_SENT: &str = "the forward failed: Refused [serverless:not_sent]";

/// One answer of a forward.
#[derive(Clone, Copy)]
enum Answer {
    /// Refused at connect: nothing sent.
    Refused,
    /// Timed out after sending.
    SentTimeout,
    /// The owner answered (a conflict, standing for any answer).
    Answered,
    /// The owner's lease is gone: nothing sent.
    Gone,
}

/// Routes naming `owner` (which may change), each forward taking the next
/// answer queued for the node it goes to, `Refused` once a queue is empty.
struct Lost {
    inner: oss_node::descriptor_routes::DescriptorRoutes,
    owner: Mutex<String>,
    /// After this many forwards the owner becomes `next`, when set.
    switch: Option<(usize, &'static str)>,
    answers: Mutex<Vec<(&'static str, VecDeque<Answer>)>>,
    sent: Mutex<Vec<String>>,
}

impl Routes for Lost {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.inner.index(name)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Node(self.owner.lock().expect("lock").clone())
    }

    fn forward(&self, node: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        let mut sent = self.sent.lock().expect("lock");
        sent.push(node.to_owned());
        if let Some((after, next)) = self.switch
            && sent.len() >= after
        {
            *self.owner.lock().expect("lock") = next.to_owned();
        }
        let answer = self
            .answers
            .lock()
            .expect("lock")
            .iter_mut()
            .find(|(n, _)| *n == node)
            .and_then(|(_, q)| q.pop_front())
            .unwrap_or(Answer::Refused);
        group
            .iter()
            .map(|_| match answer {
                Answer::Refused => failed(503, "unavailable_shards_exception", NOT_SENT),
                Answer::SentTimeout => failed(
                    503,
                    "unavailable_shards_exception",
                    "the forward failed: Timeout",
                ),
                Answer::Answered => failed(409, "version_conflict_engine_exception", "conflict"),
                Answer::Gone => failed(
                    503,
                    oss_node::cluster_owner::OWNER_GONE,
                    "no live lease names the owner",
                ),
            })
            .collect()
    }
}

fn failed(status: u16, kind: &'static str, reason: &'static str) -> ItemResult {
    ItemResult::Failed {
        status,
        error: Exception::new(kind, reason),
    }
}

struct Rig {
    c: Cluster,
    node: Node,
    routes: Arc<Lost>,
}

fn rig(
    answers: Vec<(&'static str, Vec<Answer>)>,
    switch: Option<(usize, &'static str)>,
    wait: Duration,
) -> Rig {
    let c = cluster();
    create(&c, "logs", "u1");
    let routes = Arc::new(Lost {
        inner: oss_node::descriptor_routes::DescriptorRoutes::new(
            oss_meta::DescriptorStore::new(c.store.clone(), "", oss_meta::DeleteMode::Tombstone)
                .expect("names"),
            1 << 16,
        ),
        owner: Mutex::new("peer".to_owned()),
        switch,
        answers: Mutex::new(
            answers
                .into_iter()
                .map(|(n, a)| (n, a.into_iter().collect()))
                .collect(),
        ),
        sent: Mutex::new(Vec::new()),
    });
    let kept = Arc::clone(&routes);
    let node = node_routed(&c, "node-2", 2, false, None, move |_| kept);
    node.role.set_owner_lost_wait(wait);
    Rig { c, node, routes }
}

fn sent(r: &Rig) -> Vec<String> {
    r.routes.sent.lock().expect("lock").clone()
}

fn status(result: &ItemResult) -> u16 {
    match result {
        ItemResult::Failed { status, .. } => *status,
        _ => 200,
    }
}

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn a_refused_owner_is_asked_again_until_it_answers_within_the_wait() {
    let r = rig(
        vec![(
            "peer",
            vec![
                Answer::Refused,
                Answer::Refused,
                Answer::Refused,
                Answer::Answered,
            ],
        )],
        None,
        WAIT,
    );
    let result = write(&r.node.role, "x");
    assert_eq!(status(&result), 409, "{result:?}");
    assert_eq!(sent(&r), ["peer"; 4]);
    assert_eq!(r.node.role.owner_lost_counts(), [1, 0, 0, 0], "resumed");
}

#[test]
fn a_group_goes_to_the_next_owner_once_the_view_names_it() {
    let r = rig(
        vec![("peer2", vec![Answer::Answered])],
        Some((2, "peer2")),
        WAIT,
    );
    let result = write(&r.node.role, "x");
    assert_eq!(status(&result), 409, "{result:?}");
    assert_eq!(sent(&r), ["peer", "peer", "peer2"]);
}

#[test]
fn a_forward_that_may_have_been_sent_is_never_placed_again() {
    let r = rig(vec![("peer", vec![Answer::SentTimeout])], None, WAIT);
    let result = write(&r.node.role, "x");
    assert_eq!(status(&result), 503, "{result:?}");
    assert_eq!(sent(&r), ["peer"], "sent once");
    assert_eq!(r.node.role.owner_lost_counts(), [0; 4]);
}

#[test]
fn with_no_wait_a_refused_group_answers_at_once() {
    let r = rig(vec![], None, Duration::ZERO);
    let began = Instant::now();
    let result = write(&r.node.role, "x");
    assert_eq!(status(&result), 503, "{result:?}");
    assert!(
        matches!(&result, ItemResult::Failed { error, .. } if error.reason().contains("[serverless:not_sent]"))
    );
    assert_eq!(sent(&r), ["peer"]);
    assert!(began.elapsed() < Duration::from_secs(1));
}

/// An owner whose lease is gone, still named by the view: the head decides,
/// and with no live holder this node takes the shard, as before the wait.
#[test]
fn a_gone_owner_still_in_the_view_leaves_the_shard_to_the_head() {
    let r = rig(vec![("peer", vec![Answer::Gone])], None, WAIT);
    let result = write(&r.node.role, "x");
    assert!(matches!(result, ItemResult::Written { .. }), "{result:?}");
    assert_eq!(sent(&r), ["peer"], "asked once");
    assert!(r.node.role.held("u1", 0), "taken here");
}

#[test]
fn the_wait_ends_with_the_refusal_and_makes_no_s3_request() {
    let wait = Duration::from_millis(400);
    // The same write with no wait, for the requests a write makes anyway.
    let none = rig(vec![], None, Duration::ZERO);
    let before = none.c.store.meter().total();
    write(&none.node.role, "x");
    let plain = none.c.store.meter().total() - before;
    let r = rig(vec![], None, wait);
    let before = r.c.store.meter().total();
    let began = Instant::now();
    let result = write(&r.node.role, "x");
    let took = began.elapsed();
    assert_eq!(status(&result), 503, "{result:?}");
    assert!(
        took >= wait && took < wait + Duration::from_secs(2),
        "{took:?}"
    );
    assert!(
        sent(&r).len() > 2,
        "placed again while it waited: {:?}",
        sent(&r)
    );
    assert_eq!(r.node.role.owner_lost_counts(), [0, 1, 0, 0], "gave up");
    assert_eq!(
        r.c.store.meter().total() - before,
        plain,
        "the wait adds no S3 request"
    );
}
