//! docs/specs/placement-warm-move: the holder's ask of the new owner to
//! prepare a shard, through the cluster routes.

#![cfg(feature = "writer")]

use std::sync::{Arc, Mutex};

use oss_format::NodeLease;
use oss_node::cluster_owner::{BulkSend, ClusterRoutes, IndexSource};
use oss_node::forward::ForwardError;
use oss_node::push_link::Leases;
use oss_node::writer::{PrepareOutcome, Routes};
use oss_transport::actions::placement::{
    HandedRequest, HandedResponse, PrepareRequest, PrepareResponse,
};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::client::CallError;
use oss_transport::exception::RemoteException;
use oss_writer::bulk::IndexInfo;

struct NoLeases;

impl Leases for NoLeases {
    fn current(&self) -> Arc<[NodeLease]> {
        Vec::new().into()
    }
}

struct NoIndexes;

impl IndexSource for NoIndexes {
    fn index(&self, _: &str) -> Option<IndexInfo> {
        None
    }
}

/// Answers every prepare with `answer`, and keeps what it was sent.
struct Preparing {
    seen: Arc<Mutex<Vec<(String, PrepareRequest)>>>,
    answer: fn() -> Result<PrepareResponse, ForwardError>,
}

impl BulkSend for Preparing {
    fn bulk(&self, _: &str, _: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError> {
        unreachable!("no bulk is sent")
    }

    fn prepare(
        &self,
        node: &str,
        request: &PrepareRequest,
    ) -> Result<PrepareResponse, ForwardError> {
        self.seen
            .lock()
            .expect("lock")
            .push((node.to_owned(), request.clone()));
        (self.answer)()
    }
}

/// Sends bulks only: the trait's prepare is left as it is.
struct BulkOnly;

impl BulkSend for BulkOnly {
    fn bulk(&self, _: &str, _: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError> {
        unreachable!("no bulk is sent")
    }
}

fn asked(
    answer: fn() -> Result<PrepareResponse, ForwardError>,
) -> (PrepareOutcome, Vec<(String, PrepareRequest)>) {
    let seen = Arc::new(Mutex::default());
    let routes = ClusterRoutes::new(
        NoIndexes,
        NoLeases,
        Preparing {
            seen: Arc::clone(&seen),
            answer,
        },
        "node-1",
    );
    let open = vec!["node-2".into(), "node-3".into(), "node-4".into()];
    let got = routes.prepare_remote("node-2", ("logs", "u1"), 3, 4, 9, open);
    let seen = seen.lock().expect("lock").clone();
    (got, seen)
}

#[test]
fn a_prepare_names_the_shard_its_incarnation_this_node_the_term_and_generation() {
    let (got, seen) = asked(|| {
        Ok(PrepareResponse {
            ephemeral_id: Some("e2".into()),
            refused: None,
        })
    });
    assert_eq!(got, PrepareOutcome::Ready("e2".into()));
    let [(node, request)] = seen.as_slice() else {
        panic!("one ask: {seen:?}")
    };
    assert_eq!(node, "node-2");
    assert_eq!(
        (
            request.shard.index_name.as_str(),
            request.shard.index_uuid.as_str(),
            request.shard.shard
        ),
        ("logs", "u1", 3)
    );
    assert_eq!(
        (request.from.as_str(), request.term, request.generation),
        ("node-1", 4, 9)
    );
    // This node's own reader first, then the readers it pushes to, without
    // the node asked.
    assert_eq!(request.readers, ["node-1", "node-3", "node-4"]);
}

#[test]
fn the_readers_carried_leave_out_the_new_owner_and_stop_at_the_bound() {
    use oss_node::prepare_handler::readers_to_carry;
    use oss_transport::actions::placement::MAX_PREPARE_READERS;
    assert_eq!(readers_to_carry(Vec::new(), "node-2", "node-1"), ["node-1"]);
    assert_eq!(
        readers_to_carry(vec!["node-1".into(), "node-2".into()], "node-2", "node-1"),
        ["node-1"],
        "neither repeated nor sent to itself"
    );
    assert!(readers_to_carry(Vec::new(), "node-1", "node-1").is_empty());
    let many: Vec<String> = (0..=MAX_PREPARE_READERS).map(|i| format!("r{i}")).collect();
    let carried = readers_to_carry(many, "node-2", "node-1");
    assert_eq!(carried.len(), MAX_PREPARE_READERS);
    assert_eq!(carried[0], "node-1", "the holder's own reader is kept");
    assert_eq!(carried[1], "r0");
}

#[test]
fn a_refusal_an_unknown_action_and_a_failed_call_are_told_apart() {
    let (got, _) = asked(|| {
        Ok(PrepareResponse {
            ephemeral_id: None,
            refused: Some("no room".into()),
        })
    });
    assert_eq!(got, PrepareOutcome::Refused("no room".into()));
    let (got, _) = asked(|| Ok(PrepareResponse::default()));
    assert!(matches!(got, PrepareOutcome::Refused(_)), "{got:?}");
    let (got, _) = asked(|| {
        Err(ForwardError::Failed(CallError::Remote(
            RemoteException::action_not_found("internal:serverless/placement/prepare"),
        )))
    });
    assert_eq!(got, PrepareOutcome::Unsupported);
    let (got, _) = asked(|| {
        Err(ForwardError::Failed(CallError::Remote(
            RemoteException::status("bad", "BAD_REQUEST"),
        )))
    });
    assert!(matches!(got, PrepareOutcome::Failed(_)), "{got:?}");
    let (got, _) = asked(|| Err(ForwardError::BadAnswer));
    assert!(
        matches!(&got, PrepareOutcome::Failed(why) if why.contains("BadAnswer")),
        "{got:?}"
    );
}

#[test]
fn a_shard_number_past_the_wires_range_asks_no_one() {
    let seen = Arc::new(Mutex::default());
    let routes = ClusterRoutes::new(
        NoIndexes,
        NoLeases,
        Preparing {
            seen: Arc::clone(&seen),
            answer: || Ok(PrepareResponse::default()),
        },
        "node-1",
    );
    let got = routes.prepare_remote("node-2", ("logs", "u1"), u32::MAX, 1, 1, Vec::new());
    assert!(matches!(got, PrepareOutcome::Failed(_)), "{got:?}");
    assert!(seen.lock().expect("lock").is_empty());
}

#[test]
fn a_sender_without_a_transport_asks_no_one() {
    let routes = ClusterRoutes::new(NoIndexes, NoLeases, BulkOnly, "node-1");
    assert!(matches!(
        routes.prepare_remote("node-2", ("logs", "u1"), 0, 1, 1, Vec::new()),
        PrepareOutcome::Failed(_)
    ));
    assert!(matches!(
        BulkOnly.prepare("node-2", &PrepareRequest::default()),
        Err(ForwardError::NoPeer)
    ));
}

/// Answers every word that a head was handed over with `answer`, and keeps
/// what it was sent.
struct Telling {
    seen: Arc<Mutex<Vec<(String, HandedRequest)>>>,
    answer: fn() -> Result<HandedResponse, ForwardError>,
}

impl BulkSend for Telling {
    fn bulk(&self, _: &str, _: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError> {
        unreachable!("no bulk is sent")
    }

    fn handed(&self, node: &str, request: &HandedRequest) -> Result<HandedResponse, ForwardError> {
        self.seen
            .lock()
            .expect("lock")
            .push((node.to_owned(), request.clone()));
        (self.answer)()
    }
}

fn told(
    shard: u32,
    answer: fn() -> Result<HandedResponse, ForwardError>,
) -> (bool, Vec<(String, HandedRequest)>) {
    let seen = Arc::new(Mutex::default());
    let routes = ClusterRoutes::new(
        NoIndexes,
        NoLeases,
        Telling {
            seen: Arc::clone(&seen),
            answer,
        },
        "node-1",
    );
    let got = routes.handed_remote("node-2", ("logs", "u1"), shard, b"head", 9);
    let seen = seen.lock().expect("lock").clone();
    (got, seen)
}

#[test]
fn a_handed_word_names_the_shard_this_node_the_head_and_generation_and_reads_whether_it_opened() {
    let (got, seen) = told(3, || Ok(HandedResponse { opened: true }));
    assert!(got);
    let [(node, request)] = seen.as_slice() else {
        panic!("one word: {seen:?}")
    };
    assert_eq!(node, "node-2");
    assert_eq!(
        (
            request.shard.index_name.as_str(),
            request.shard.index_uuid.as_str(),
            request.shard.shard,
            request.from.as_str(),
            request.head.as_slice(),
            request.generation,
        ),
        ("logs", "u1", 3, "node-1", &b"head"[..], 9)
    );
    assert!(!told(3, || Ok(HandedResponse { opened: false })).0);
    assert!(!told(3, || Err(ForwardError::BadAnswer)).0);
    let (got, seen) = told(u32::MAX, || Ok(HandedResponse { opened: true }));
    assert!(!got && seen.is_empty(), "past the wire's range: no word");
    let routes = ClusterRoutes::new(NoIndexes, NoLeases, BulkOnly, "node-1");
    assert!(!routes.handed_remote("node-2", ("logs", "u1"), 0, b"head", 9));
}
