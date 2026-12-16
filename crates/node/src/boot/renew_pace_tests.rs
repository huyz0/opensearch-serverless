//! Tests of the lease digest's pace on the lease thread (spec
//! `docs/specs/zone-loss-takeover` Z21).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};
use oss_types::settings::{Live, Snapshot};

use super::{ViewPlan, pace, refresh};

const KEY: &str = "serverless.lease.digest.fast_min_members";

fn settings(value: Option<&str>) -> Snapshot {
    Snapshot {
        generation: 1,
        values: value
            .map(|v| BTreeMap::from([(KEY.to_owned(), v.to_owned())]))
            .unwrap_or_default(),
    }
}

/// Memberships of `n` nodes on one store, 3 s leases, enrolled and refreshed.
fn nodes(n: usize) -> Vec<Membership> {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let nodes: Vec<Membership> = (0..n)
        .map(|_| {
            let config = LeaseConfig {
                ttl_millis: 3_000,
                max_members: 8,
                conditional_deletes: false,
            };
            Membership::new(Arc::clone(&store), "d/", Arc::new(SystemClock), config)
                .expect("membership")
        })
        .collect();
    for (i, node) in nodes.iter().enumerate() {
        let lease = oss_format::NodeLease::new(&format!("n{i}"), "e", "127.0.0.1:1", 0);
        node.renew(&lease).expect("renew");
    }
    for node in &nodes {
        node.refresh().expect("refresh");
    }
    nodes
}

#[test]
fn the_cluster_setting_sets_the_pace_and_a_bad_value_keeps_it() {
    let node = &nodes(1)[0];
    pace(node, &settings(None));
    assert_eq!(node.digest_fast_min_members(), 20, "the default");
    pace(node, &settings(Some("1")));
    assert_eq!(node.digest_fast_min_members(), 1);
    pace(node, &settings(Some("oops")));
    assert_eq!(node.digest_fast_min_members(), 1, "kept");
}

#[test]
fn the_digest_writer_refreshes_between_periods_when_its_write_is_due_and_no_other_node_does() {
    let nodes = nodes(2);
    let live = Arc::new(Live::new());
    live.replace(settings(Some("2")));
    let plan: ViewPlan = (None, 0, live);
    nodes[0].refresh().expect("refresh");
    assert!(
        refresh(&nodes[0], &plan, false).is_none(),
        "written just now"
    );
    // A sixth of the 3 s lifetime on, the writer's next write is due.
    std::thread::sleep(Duration::from_millis(550));
    assert!(refresh(&nodes[1], &plan, false).is_none(), "not the writer");
    assert!(refresh(&nodes[0], &plan, false).is_some());
}

#[test]
fn a_renewal_landing_after_failing_ones_brings_a_refresh_into_its_tick() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as Arc<dyn BlobStore>;
    let config = LeaseConfig {
        ttl_millis: 60_000,
        max_members: 8,
        conditional_deletes: false,
    };
    let node = Membership::new(store, "d/", Arc::new(SystemClock), config).expect("membership");
    let lease = oss_format::NodeLease::new("n0", "e", "127.0.0.1:1", 0);
    node.renew(&lease).expect("renew");
    node.refresh().expect("refresh");
    let plan: ViewPlan = (None, 0, Arc::new(Live::new()));
    assert!(refresh(&node, &plan, false).is_none(), "not due");
    emulator.fail_next(oss_blob::S3Op::Put, 1);
    assert!(node.renew(&lease).is_err());
    assert!(refresh(&node, &plan, false).is_none(), "still failing");
    node.renew(&lease).expect("renew");
    assert!(
        refresh(&node, &plan, false).is_some(),
        "read with the renewal"
    );
    assert!(refresh(&node, &plan, false).is_none(), "once");
}
