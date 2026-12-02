//! docs/specs/placement-warm-move: the new owner's side of a prepare. It
//! answers its process's ephemeral id, or why it will not; over a real
//! socket the holder reads that answer, and a node that does not know the
//! action (a Java node) refuses it, which the holder reads as a refusal.

#![allow(clippy::disallowed_methods)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hand_back::support::*;
use hand_back::*;
use oss_blob::BlobStore;
use oss_cluster::{EarlyRevoke, LeaseClock, LeaseConfig, Membership, SystemClock, TcpProbe};
use oss_format::NodeLease;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::forward::{BulkForwarder, ForwardError};
use oss_node::prepare_handler::{HandedHandler, PrepareHandler};
use oss_node::push_link::Leases;
use oss_node::writer::{CommitSink, PREPARED_MARKERS, PREPARED_NAME_BYTES, WriterRole};
use oss_transport::actions::placement::{
    HANDED_ACTION, HandedRequest, PREPARE_ACTION, PrepareRequest,
};
use oss_transport::actions::tail::ShardRef;
use oss_transport::auth::{AuthConfig, Authenticator, Guarded, SecretSource, Secrets, identity};
use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::server::{Handlers, Server, ServerConfig};
use oss_transport::version::WireVersion;

/// node-1 writing index `a` (uuid `ua`), and node-2 holding nothing, both
/// taking heads through the shared head store.
fn two() -> (Cluster, Node, Node) {
    let (c, one) = writing(&["a".to_owned()], false);
    let two = node(&c, "node-2", 1, false, None);
    (c, one, two)
}

#[test]
fn a_prepare_answers_this_processes_ephemeral_id_and_remembers_the_term_and_generation() {
    let (_c, _one, two) = two();
    assert_eq!(two.role.prepared("ua", 0), None);
    assert_eq!(two.role.prepare(("a", "ua"), 0, 3, 7).as_deref(), Ok("e2"));
    assert_eq!(two.role.prepared("ua", 0), Some((3, 7)));
    assert_eq!(two.role.prepared("ua", 1), None);
    assert_eq!(two.role.prepared("ub", 0), None);
    assert_eq!(two.role.prepare(("a", "ua"), 0, 3, 8).as_deref(), Ok("e2"));
    assert_eq!(
        two.role.prepared("ua", 0),
        Some((3, 8)),
        "the same term again"
    );
    assert_eq!(two.role.prepare(("a", "ua"), 0, 4, 9).as_deref(), Ok("e2"));
    assert_eq!(two.role.prepared("ua", 0), Some((4, 9)), "a newer term");
    let why = two
        .role
        .prepare(("a", "ua"), 0, 3, 10)
        .expect_err("older term");
    assert!(why.contains("newer term"), "{why}");
    assert_eq!(two.role.prepared("ua", 0), Some((4, 9)));
}

#[test]
fn a_prepare_expires_and_an_expired_one_does_not_hold_back_an_older_term() {
    let (_c, _one, two) = two();
    two.role.set_prepared_millis(0);
    assert!(two.role.prepare(("a", "ua"), 0, 5, 1).is_ok());
    assert_eq!(two.role.prepared("ua", 0), None, "expired at once");
    two.role.set_prepared_millis(60_000);
    assert_eq!(two.role.prepare(("a", "ua"), 0, 4, 2).as_deref(), Ok("e2"));
    assert_eq!(two.role.prepared("ua", 0), Some((4, 2)));
}

#[test]
fn a_prepare_naming_a_uuid_past_the_bound_is_refused() {
    let (_c, _one, two) = two();
    let long = "u".repeat(PREPARED_NAME_BYTES + 1);
    let why = two
        .role
        .prepare(("a", &long), 0, 1, 1)
        .expect_err("too long");
    assert!(why.contains("too long"), "{why}");
    let longest = "u".repeat(PREPARED_NAME_BYTES);
    assert!(two.role.prepare(("a", &longest), 0, 1, 1).is_ok());
}

#[test]
fn a_prepare_of_a_shard_held_here_is_refused() {
    let (_c, one, _two) = two();
    let why = one
        .role
        .prepare(("a", "ua"), 0, 1, 1)
        .expect_err("held here");
    assert!(why.contains("held here"), "{why}");
    assert_eq!(one.role.prepared("ua", 0), None);
}

#[test]
fn prepares_past_the_cap_are_refused_and_a_repeat_is_not() {
    let (_c, _one, two) = two();
    for i in 0..PREPARED_MARKERS {
        two.role
            .prepare(("a", &format!("u{i}")), 0, 1, 1)
            .expect("room");
    }
    let why = two.role.prepare(("a", "over"), 0, 1, 1).expect_err("full");
    assert!(why.contains("too many"), "{why}");
    assert_eq!(two.role.prepared("over", 0), None);
    assert_eq!(
        two.role.prepare(("a", "u0"), 0, 2, 2).as_deref(),
        Ok("e2"),
        "a shard already prepared is renewed"
    );
}

#[test]
fn a_full_set_of_expired_prepares_makes_room() {
    let (_c, _one, two) = two();
    two.role.set_prepared_millis(0);
    for i in 0..PREPARED_MARKERS {
        two.role
            .prepare(("a", &format!("u{i}")), 0, 1, 1)
            .expect("room");
    }
    two.role.set_prepared_millis(60_000);
    assert_eq!(
        two.role.prepare(("a", "next"), 0, 1, 1).as_deref(),
        Ok("e2")
    );
    assert_eq!(two.role.prepared("next", 0), Some((1, 1)));
}

const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

struct Secret;

impl SecretSource for Secret {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
            generation: 1,
            current: SECRET.to_owned(),
            previous: None,
            rotated_at_millis: 0,
        }))
    }

    fn refresh(&self) {}
}

fn auth(who: &str) -> Arc<Authenticator> {
    Arc::new(Authenticator::new(
        AuthConfig {
            identity: who.to_owned(),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Secret),
        Arc::new(|| 1_000_000),
    ))
}

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 64 << 20)
            .expect("fits"),
    )
}

struct Fixed(Arc<[NodeLease]>);

impl Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0)
    }
}

/// node-2's transport server, answering prepares from `role` when given
/// one, and knowing no action otherwise (as a Java node knows no prepare).
fn serve(role: Option<Arc<WriterRole>>) -> Server {
    let mut handlers: Handlers = HashMap::new();
    if let Some(role) = role {
        handlers.insert(
            PREPARE_ACTION.into(),
            Arc::new(Guarded::new(
                auth(&identity("node-2", "e2")),
                PrepareHandler::new(Arc::clone(&role), "node-2"),
            )),
        );
        handlers.insert(
            HANDED_ACTION.into(),
            Arc::new(Guarded::new(
                auth(&identity("node-2", "e2")),
                HandedHandler::new(role),
            )),
        );
    }
    let node = DiscoveryNode {
        name: "node-2".into(),
        id: "node-2".into(),
        ephemeral_id: "e2".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: "127.0.0.1".parse().expect("ip"),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: vec![NodeRole::data()],
        version: WireVersion::SHELL,
    };
    Server::bind(
        "127.0.0.1:0".parse().expect("addr"),
        ServerConfig::new(node, "cluster", 4),
        budget(),
        handlers,
    )
    .expect("binds")
}

/// node-1's forwarder, finding node-2 at `server`.
fn holder(c: &Cluster, server: &Server) -> BulkForwarder<Fixed> {
    let store: Arc<dyn BlobStore> = c.store.clone();
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let config = LeaseConfig {
        ttl_millis: 60_000,
        max_members: 16,
        conditional_deletes: false,
    };
    let membership = Membership::new(store, "", Arc::clone(&clock), config).expect("membership");
    BulkForwarder::new(
        Arc::new(Client::new(ClientConfig::default(), budget())),
        auth(&identity("node-1", "e1")),
        Fixed(
            vec![NodeLease::new(
                "node-2",
                "e2",
                &server.address().to_string(),
                i64::MAX,
            )]
            .into(),
        ),
        Arc::new(EarlyRevoke::new(
            Arc::new(membership),
            Arc::new(TcpProbe::default()),
            false,
        )),
        clock,
    )
}

fn ask(index_uuid: &str, shard: i32) -> PrepareRequest {
    PrepareRequest {
        shard: ShardRef {
            index_name: "a".into(),
            index_uuid: index_uuid.into(),
            shard,
        },
        from: "node-1".into(),
        term: 2,
        generation: 5,
        ..PrepareRequest::default()
    }
}

#[test]
fn a_prepare_sent_over_the_transport_reads_the_new_owners_ephemeral_id_or_its_refusal() {
    let (c, one, two) = two();
    let server = serve(Some(Arc::clone(&two.role)));
    let f = holder(&c, &server);
    let answer = f.prepare("node-2", &ask("ua", 0)).expect("answers");
    assert_eq!(answer.ephemeral_id.as_deref(), Some("e2"));
    assert_eq!(answer.refused, None);
    assert_eq!(two.role.prepared("ua", 0), Some((2, 5)));

    let held_there = serve(Some(Arc::clone(&one.role)));
    let answer = holder(&c, &held_there)
        .prepare("node-2", &ask("ua", 0))
        .expect("answers");
    assert_eq!(answer.ephemeral_id, None);
    assert!(
        answer
            .refused
            .as_deref()
            .is_some_and(|w| w.contains("held here")),
        "{answer:?}"
    );

    let err = f.prepare("node-2", &ask("ua", -1)).expect_err("bad shard");
    assert!(
        matches!(&err, ForwardError::Failed(CallError::Remote(e)) if !e.is_action_not_found()),
        "{err}"
    );
    assert!(matches!(
        f.prepare("node-9", &ask("ua", 0)),
        Err(ForwardError::NoPeer)
    ));
}

/// A commit sink keeping the readers it is told hold a shard.
#[derive(Default)]
struct Kept(Mutex<Vec<(String, u32, String)>>);

impl CommitSink for Kept {
    fn published(&self, _: &str, _: &str, _: u32, _: &[u8], _: bool) {}

    fn holds(&self, index: &str, shard: u32, reader: &str) {
        self.0
            .lock()
            .expect("lock")
            .push((index.to_owned(), shard, reader.to_owned()));
    }
}

#[test]
fn a_prepare_counts_the_readers_it_names_but_this_node_and_a_refused_one_none() {
    let (c, one, two) = two();
    let kept = Arc::new(Kept::default());
    assert!(
        two.role
            .set_commit_sink(Arc::clone(&kept) as Arc<dyn CommitSink>)
    );
    let server = serve(Some(Arc::clone(&two.role)));
    let f = holder(&c, &server);
    let mut request = ask("ua", 0);
    request.readers = vec!["node-1".into(), "node-2".into(), "node-3".into()];
    let answer = f.prepare("node-2", &request).expect("answers");
    assert_eq!(answer.ephemeral_id.as_deref(), Some("e2"));
    assert_eq!(
        *kept.0.lock().expect("lock"),
        [
            ("a".to_owned(), 0, "node-1".to_owned()),
            ("a".to_owned(), 0, "node-3".to_owned())
        ],
        "every reader named but this node's own"
    );

    // node-1 holds the shard, so it refuses the prepare and counts no one.
    let refused = Arc::new(Kept::default());
    assert!(
        one.role
            .set_commit_sink(Arc::clone(&refused) as Arc<dyn CommitSink>)
    );
    let held_there = serve(Some(Arc::clone(&one.role)));
    let answer = holder(&c, &held_there)
        .prepare("node-2", &request)
        .expect("answers");
    assert!(answer.refused.is_some(), "{answer:?}");
    assert!(refused.0.lock().expect("lock").is_empty());
}

#[test]
fn a_node_that_does_not_know_the_prepare_action_refuses_it_and_prepares_nothing() {
    let (c, _one, two) = two();
    let java = serve(None);
    let err = holder(&c, &java)
        .prepare("node-2", &ask("ua", 0))
        .expect_err("unknown action");
    assert!(
        matches!(&err, ForwardError::Failed(CallError::Remote(e)) if e.is_action_not_found()),
        "{err}"
    );
    assert_eq!(two.role.prepared("ua", 0), None);
}

#[test]
fn a_handed_word_sent_over_the_transport_reads_whether_the_shard_opened() {
    let (c, _one, two) = two();
    let server = serve(Some(Arc::clone(&two.role)));
    let word = |shard: i32, head: &[u8]| HandedRequest {
        shard: ShardRef {
            index_name: "a".into(),
            index_uuid: "ua".into(),
            shard,
        },
        from: "node-1".into(),
        head: head.to_vec(),
        generation: -1,
        ..HandedRequest::default()
    };
    // Not prepared there: answered, and nothing opened.
    let f = holder(&c, &server);
    let answer = f.handed("node-2", &word(0, b"a head")).expect("answers");
    assert!(!answer.opened);
    assert!(!two.role.held("ua", 0));
    let err = f
        .handed("node-2", &word(-1, b"a head"))
        .expect_err("bad shard");
    assert!(
        matches!(&err, ForwardError::Failed(CallError::Remote(e)) if !e.is_action_not_found()),
        "{err}"
    );
    let java = serve(None);
    let err = holder(&c, &java)
        .handed("node-2", &word(0, b"a head"))
        .expect_err("unknown action");
    assert!(
        matches!(&err, ForwardError::Failed(CallError::Remote(e)) if e.is_action_not_found()),
        "{err}"
    );
    assert!(matches!(
        f.handed("node-9", &word(0, b"a head")),
        Err(ForwardError::NoPeer)
    ));
}
