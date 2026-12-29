use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::routing::shard::{AllocationId, ShardRouting, state};
use oss_stock_cluster_state::wire::settings::SettingValue;

use super::*;
use crate::copy::ShardId;

fn on_node(info: Option<UnassignedInfo>) -> Copy {
    Copy {
        shard: ShardId::new(
            &Index {
                name: "i".into(),
                uuid: "u".into(),
            },
            0,
        ),
        routing: ShardRouting {
            current_node_id: Some("n2".into()),
            relocating_node_id: None,
            primary: false,
            search_only: false,
            state: state::INITIALIZING,
            recovery_source: None,
            unassigned_info: info,
            allocation_id: Some(AllocationId {
                id: "a".into(),
                relocation_id: None,
                split_child_ids: None,
                parent_id: None,
            }),
            expected_shard_size: Some(1),
        },
        unassigned_nanos: 0,
    }
}

#[test]
fn failures_count_up_and_remember_their_nodes() {
    let first = failed_shard(&on_node(None), "boom", None, 5);
    assert_eq!(first.reason, reason::ALLOCATION_FAILED);
    assert_eq!(
        first.message.as_deref(),
        Some("failed shard on node [n2]: boom")
    );
    assert_eq!(
        (first.failed_allocations, first.unassigned_time_millis),
        (1, 5)
    );
    assert!(first.failed_node_ids.is_empty() && !first.delayed);
    let mut previous = plain(reason::ALLOCATION_FAILED, "x".into(), 1, false);
    previous.failed_allocations = 2;
    previous.failed_node_ids = Set::from_vec(vec!["n1".into()]);
    let again = failed_shard(&on_node(Some(previous.clone())), "again", None, 6);
    assert_eq!(again.failed_allocations, 3);
    assert_eq!(
        again.failed_node_ids,
        Set::from_vec(vec!["n2".into(), "n1".into()])
    );
    previous.failed_node_ids = Set::from_vec(vec!["n2".into()]);
    let same = failed_shard(&on_node(Some(previous)), "same node", None, 6);
    assert_eq!(same.failed_node_ids.len(), 1);
    assert_eq!(status::NO_ATTEMPT, same.last_allocation_status);
}

fn settings(pairs: &[(&str, Option<&str>)]) -> Settings {
    let mut s = Settings::default();
    for (k, v) in pairs {
        let value = v.map_or(SettingValue::Null, |v| SettingValue::String(v.into()));
        s.0.insert((*k).to_owned(), value);
    }
    s
}

#[test]
fn the_index_timeout_wins_then_the_cluster_then_a_minute() {
    let none = Settings::default();
    assert_eq!(
        node_left_timeout_nanos(&none, &none),
        Ok(DEFAULT_NODE_LEFT_TIMEOUT_NANOS)
    );
    let cluster = settings(&[(CLUSTER_NODE_LEFT_TIMEOUT, Some("2s"))]);
    assert_eq!(node_left_timeout_nanos(&none, &cluster), Ok(2_000_000_000));
    let index = settings(&[(INDEX_NODE_LEFT_TIMEOUT, Some("0"))]);
    assert_eq!(node_left_timeout_nanos(&index, &cluster), Ok(0));
    let null = settings(&[(INDEX_NODE_LEFT_TIMEOUT, None)]);
    assert_eq!(
        node_left_timeout_nanos(&null, &cluster),
        Ok(DEFAULT_NODE_LEFT_TIMEOUT_NANOS)
    );
    let negative = settings(&[(INDEX_NODE_LEFT_TIMEOUT, Some("-1"))]);
    let refused = node_left_timeout_nanos(&negative, &none).unwrap_err();
    assert!(
        refused.to_string().contains("must be >= [0ms]"),
        "{refused}"
    );
    let bad = settings(&[(CLUSTER_NODE_LEFT_TIMEOUT, Some("soon"))]);
    assert!(node_left_timeout_nanos(&none, &bad).is_err());
}

#[test]
fn the_remaining_delay_never_goes_below_zero() {
    assert_eq!(remaining_delay(100, 40, 100), 40);
    assert_eq!(remaining_delay(100, 0, 50), 0);
    // A clock read before the copy's time counts no time served.
    assert_eq!(remaining_delay(10, 40, 100), 100);
}
