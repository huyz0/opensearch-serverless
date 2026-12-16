//! docs/specs/index-close-open AC-1 to AC-4: a shard a reader holds open
//! stops answering within the recheck interval of `index.blocks.read` being
//! set, and answers again once it is lifted, for one descriptor GET an
//! interval and none while idle.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use oss_blob::{S3Op, SliceSource};
use oss_mem::MemoryBudget;
use oss_node::search::recheck::READ_BLOCK_RECHECK_MILLIS;
use oss_node::search::start_reader;
use oss_testkit::index::{Spec, blobs};
use oss_types::settings::{Live, Snapshot};

use crate::support::{NODE, Node, budget_config, counts, put_built, request, server_config, store};

/// A reader over one built index `shut`, held open by a first search, with the
/// recheck interval at `millis`.
fn held(millis: u32) -> (Node, Spec, Arc<Live>) {
    let store = store();
    let spec = Spec::new("shut", 3);
    put_built(&store, &spec);
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let (server, service) = start_reader(
        listener,
        server_config(),
        Arc::clone(&store),
        "",
        NODE,
        &MemoryBudget::new(&budget_config()),
    )
    .expect("starts");
    let live = Arc::new(Live::new());
    service.set_settings(Arc::clone(&live), BTreeMap::new());
    live.replace(Snapshot {
        generation: 1,
        values: [(
            READ_BLOCK_RECHECK_MILLIS.key().to_owned(),
            millis.to_string(),
        )]
        .into(),
    });
    let node = Node {
        server,
        store,
        service,
    };
    assert_eq!(search(&node).0, 200, "the first search opens the shard");
    (node, spec, live)
}

fn search(node: &Node) -> (u16, String) {
    let r = request(node.addr(), "GET", "/shut/_search", None);
    (r.status, r.text())
}

/// Rewrites the descriptor of `spec`'s index with `settings`.
fn settings(node: &Node, spec: &Spec, settings: &str) {
    let mut changed = spec.clone();
    changed.settings = settings.to_owned();
    let (key, bytes) = blobs("", &changed).remove(0);
    node.store
        .put(&key, &mut SliceSource::new(&bytes))
        .expect("puts the descriptor");
}

const BLOCKED: &str = r#"{"index.blocks.read":"true"}"#;

#[test]
fn a_held_shard_answers_403_once_the_interval_passes_and_opens_again_when_lifted() {
    let (node, spec, _live) = held(1);
    settings(&node, &spec, BLOCKED);
    sleep(Duration::from_millis(20));
    let (status, body) = search(&node);
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("cluster_block_exception"), "{body}");
    assert_eq!(node.service.open_indexes(), 0, "the held shard was let go");
    settings(&node, &spec, "{}");
    assert_eq!(
        search(&node).0,
        200,
        "a lifted block opens the shard afresh"
    );
}

#[test]
fn within_the_interval_a_held_shard_still_answers_and_asks_for_nothing() {
    let (node, spec, _live) = held(60_000);
    settings(&node, &spec, BLOCKED);
    let before = counts(&node.store);
    assert_eq!(search(&node).0, 200);
    assert_eq!(
        counts(&node.store),
        before,
        "no request inside the interval"
    );
}

#[test]
fn an_interval_of_zero_keeps_the_old_behaviour() {
    let (node, spec, _live) = held(0);
    settings(&node, &spec, BLOCKED);
    sleep(Duration::from_millis(20));
    assert_eq!(search(&node).0, 200, "off: a held shard is not rechecked");
}

#[test]
fn an_unblocked_held_shard_costs_one_descriptor_get_an_interval() {
    // An interval much longer than the shards of one search take to start: at
    // 1 ms a slow runner let a second shard of the same search find it due
    // again and read a second time.
    let (node, _spec, _live) = held(100);
    sleep(Duration::from_millis(150));
    let before = counts(&node.store);
    assert_eq!(search(&node).0, 200);
    let after = counts(&node.store);
    let get = S3Op::ALL.iter().position(|o| *o == S3Op::Get).expect("get");
    for (i, (a, b)) in after.iter().zip(before.iter()).enumerate() {
        let want = u64::from(i == get);
        assert_eq!(a - b, want, "{:?}", S3Op::ALL[i]);
    }
}
