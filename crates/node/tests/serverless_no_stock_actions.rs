//! docs/specs/stock-member AC-12: a serverless node registers none of the
//! actions a stock member serves. Each one, sent to a booted serverless
//! node, gets the unknown-action error, in a build with or without the
//! `stock` feature.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::{NodeConfig, start};
use oss_testkit::TempDir;
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};

/// The actions a stock member serves, pinned by name: the Zen2 follower's
/// the nodes-level ones Java nodes send to every member, and the
/// shard-level ones a Java coordinator sends a copy's node.
const STOCK_ACTIONS: [&str; 27] = [
    "internal:discovery/request_peers",
    "internal:cluster/coordination/join",
    "internal:cluster/coordination/join/validate",
    "internal:cluster/coordination/join/validate_compressed",
    "internal:cluster/coordination/start_join",
    "internal:cluster/coordination/publish_state",
    "internal:cluster/coordination/publish_remote_state",
    "internal:cluster/coordination/commit_state",
    "internal:coordination/fault_detection/follower_check",
    "internal:coordination/fault_detection/leader_check",
    "internal:cluster/request_pre_vote",
    "cluster:monitor/nodes/info[n]",
    "cluster:monitor/nodes/stats[n]",
    "cluster:monitor/nodes/usage[n]",
    "cluster:monitor/nodes/hot_threads[n]",
    "indices:data/write/bulk[s]",
    "indices:data/write/bulk[s][p]",
    "indices:data/write/bulk[s][r]",
    "indices:data/read/get[s]",
    "indices:data/read/mget[shard][s]",
    "indices:data/read/search[phase/query]",
    "indices:data/read/search[phase/fetch/id]",
    "indices:data/read/search[can_match]",
    "indices:data/read/search[free_context]",
    "indices:admin/refresh[s]",
    "indices:admin/flush[s]",
    "indices:monitor/stats[n]",
];

#[test]
fn a_serverless_node_answers_every_stock_action_as_unknown() {
    let dir = TempDir::new("no-stock-actions");
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    let budget = MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::Transport, 16 << 20)
            .unwrap(),
    );
    let client = Client::new(ClientConfig::default(), budget);
    let peer = PeerId {
        address: node.transport_addr(),
        ephemeral_id: Some(node.ephemeral_id().to_owned()),
        zone: None,
    };
    for action in STOCK_ACTIONS {
        let call = Call {
            action,
            headers: &[],
            compress: false,
            deadline: Instant::now().checked_add(Duration::from_secs(10)).unwrap(),
        };
        match client.call(&peer, call, |out| out.bytes(&[])) {
            Err(CallError::Remote(e)) => {
                let text = format!("{e:?}");
                let expected = format!("No handler for action [{action}]");
                assert!(text.contains(&expected), "{action}: {text}");
            }
            Ok(_) => panic!("{action}: answered"),
            Err(other) => panic!("{action}: {other:?}"),
        }
    }
}
