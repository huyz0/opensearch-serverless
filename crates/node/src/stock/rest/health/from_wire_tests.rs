use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::stream::TaskId;

use super::super::compute::tests::recorded;
use super::*;

/// What `GET _cluster/health` sends through a Java node.
pub(crate) fn request() -> ClusterHealthRequest {
    ClusterHealthRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: TimeValue {
            duration: 30,
            unit: 3,
        },
        local: false,
        indices: Vec::new(),
        timeout: TimeValue {
            duration: 30,
            unit: 3,
        },
        wait_for_status: None,
        wait_for_no_relocating_shards: false,
        wait_for_active_shards: 0,
        wait_for_nodes: String::new(),
        wait_for_events: None,
        wait_for_no_initializing_shards: false,
        // `lenientExpandHidden`.
        options: IndicesOptions {
            options: 0b101,
            expand_wildcards: 0b111,
        },
        awareness_attribute: None,
        level: level::CLUSTER,
        ensure_node_weighed_in: false,
        apply_level_at_transport_layer: true,
    }
}

fn checked(r: &ClusterHealthRequest, version: u32) -> Checked {
    Ask::from_wire(r)
        .unwrap()
        .check(&recorded(version), Ask::star_is_all(r))
        .unwrap()
}

#[test]
fn a_plain_request_holds_at_once_at_the_level_it_asks() {
    let mut r = request();
    let h = checked(&r, 9);
    assert!(h.done);
    assert_eq!(h.status, Status::Green);
    assert!(h.health.indices.is_empty(), "the cluster level");
    r.level = level::INDICES;
    let h = checked(&r, 9);
    assert!(!h.health.indices.is_empty());
    assert!(h.health.indices.iter().all(|i| i.shards.is_empty()));
    r.apply_level_at_transport_layer = false;
    r.level = level::CLUSTER;
    let h = checked(&r, 9);
    assert!(
        h.health.indices.iter().all(|i| !i.shards.is_empty()),
        "every shard without the level applied"
    );
    r.apply_level_at_transport_layer = true;
    r.level = level::SHARDS;
    assert!(
        checked(&r, 9)
            .health
            .indices
            .iter()
            .all(|i| !i.shards.is_empty())
    );
}

#[test]
fn each_wait_holds_only_when_the_state_meets_it() {
    let mut r = request();
    r.wait_for_status = Some(0);
    assert!(checked(&r, 9).done, "green");
    assert!(!checked(&r, 16).done, "yellow");
    r.wait_for_status = Some(1);
    assert!(checked(&r, 16).done);
    r = request();
    r.wait_for_nodes = ">=3".to_owned();
    assert!(checked(&r, 9).done);
    r.wait_for_nodes = "lt(3)".to_owned();
    assert!(!checked(&r, 9).done);
    r = request();
    r.wait_for_active_shards = -1;
    assert!(checked(&r, 9).done, "all active");
    assert!(!checked(&r, 16).done, "one unassigned");
    r.wait_for_active_shards = 5;
    assert!(!checked(&r, 9).done, "four active");
    r.wait_for_active_shards = 4;
    assert!(checked(&r, 9).done);
    r = request();
    r.indices = vec!["logs".to_owned()];
    assert!(checked(&r, 9).done);
    r.indices = vec!["missing".to_owned()];
    let h = checked(&r, 9);
    assert!(!h.done);
    assert_eq!(h.status, Status::Red, "a missing index is red");
    r.indices = vec!["*".to_owned()];
    assert!(checked(&r, 9).done, "every index");
    r.options.expand_wildcards = 0b1;
    assert!(
        Ask::from_wire(&r)
            .unwrap()
            .check(&recorded(9), Ask::star_is_all(&r))
            .is_err(),
        "a pattern over open indices only is not resolved here"
    );
}

#[test]
fn what_this_node_does_not_answer_is_refused_by_name() {
    let mut r = request();
    r.level = level::AWARENESS_ATTRIBUTES;
    assert!(
        Ask::from_wire(&r)
            .unwrap_err()
            .contains("awareness_attributes")
    );
    r = request();
    r.options.options = 0b100;
    assert!(
        Ask::from_wire(&r)
            .unwrap_err()
            .contains("ignore_unavailable=false")
    );
    r = request();
    r.wait_for_status = Some(9);
    assert!(Ask::from_wire(&r).unwrap_err().contains("[9]"));
    r = request();
    r.wait_for_events = Some(6);
    assert!(Ask::from_wire(&r).unwrap_err().contains("priority for [6]"));
    r = request();
    r.wait_for_nodes = ">=x".to_owned();
    assert!(Ask::from_wire(&r).unwrap_err().contains("For input string"));
}

#[test]
fn a_time_value_reads_in_its_unit_and_a_negative_one_is_none() {
    assert_eq!(
        duration(TimeValue {
            duration: 30,
            unit: 3
        }),
        Duration::from_secs(30)
    );
    assert_eq!(duration(TimeValue::millis(250)), Duration::from_millis(250));
    assert_eq!(
        duration(TimeValue {
            duration: 2,
            unit: 4
        }),
        Duration::from_secs(120)
    );
    assert_eq!(
        duration(TimeValue {
            duration: -1,
            unit: 3
        }),
        Duration::ZERO
    );
    assert_eq!(
        duration(TimeValue {
            duration: 5,
            unit: 9
        }),
        Duration::from_nanos(5)
    );
    let mut r = request();
    r.timeout = TimeValue::millis(0);
    assert!(Ask::from_wire(&r).unwrap().timeout().is_zero());
}
