//! docs/specs/coordinator-cluster-health AC-2 and AC-7: the wait parameters of cluster health.

use crate::cluster_support::{get, health_of, rig};
use oss_coordinator::cluster::health::HeadRead;

#[test]
fn what_cannot_be_counted_is_501_and_what_stock_rejects_is_400() {
    let r = rig();
    // A count of active shards over the whole cluster would read every shard.
    for (query, words) in [
        (
            "wait_for_active_shards=2",
            "wait_for_active_shards with a count needs an index",
        ),
        (
            "level=nodes",
            "level must be 'cluster', 'indices' or 'shards'",
        ),
    ] {
        let reply = get(&r, &format!("/_cluster/health?{query}"));
        assert_eq!(reply.status, 501, "{query}: {}", reply.text());
        assert!(reply.text().contains("unsupported_health_parameter"));
        assert!(reply.text().contains(words), "{query}: {}", reply.text());
    }
    // Values stock rejects are its 400s; the conditions that hold here are met at once.
    for (query, words) in [
        (
            "wait_for_status=blue",
            "No enum constant org.opensearch.cluster.health.ClusterHealthStatus.BLUE",
        ),
        (
            "wait_for_events=bogus",
            "No enum constant org.opensearch.common.Priority.BOGUS",
        ),
        (
            "wait_for_active_shards=-1",
            "shard count cannot be a negative value",
        ),
        (
            "wait_for_active_shards=abc",
            "cannot parse ActiveShardCount[abc]",
        ),
    ] {
        let reply = get(&r, &format!("/_cluster/health?{query}"));
        assert_eq!(reply.status, 400, "{query}: {}", reply.text());
        assert!(reply.text().contains("illegal_argument_exception"));
        assert!(reply.text().contains(words), "{query}: {}", reply.text());
    }
    for met in [
        "wait_for_status=red",
        "wait_for_events=normal",
        "wait_for_active_shards=all",
        "wait_for_active_shards=0",
    ] {
        let reply = get(&r, &format!("/_cluster/health?{met}&timeout=0ms"));
        assert_eq!(reply.status, 200, "{met}: {}", reply.text());
    }
}

#[test]
fn a_count_of_active_shards_is_met_by_the_figure_the_answer_shows() {
    let r = rig();
    health_of(
        &r,
        "logs",
        &[
            (0, HeadRead::Owned { held: true }),
            (1, HeadRead::Owned { held: true }),
            (2, HeadRead::Unreadable),
        ],
    );
    let met = |n: &str| {
        get(
            &r,
            &format!("/_cluster/health/logs?wait_for_active_shards={n}&timeout=0ms"),
        )
    };
    let two = met("2");
    assert_eq!(two.status, 200, "{}", two.text());
    assert!(
        two.text().contains(r#""active_shards":2"#),
        "{}",
        two.text()
    );
    assert_eq!(met("0").status, 200);
    let three = met("3");
    assert_eq!(three.status, 408, "{}", three.text());
    assert!(three.text().contains(r#""timed_out":true"#));
    // `all` counts the shard whose head could not be read.
    assert_eq!(met("all").status, 408);
}
