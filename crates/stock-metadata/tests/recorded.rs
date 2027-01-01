//! Every case `tests/fixtures/DeleteRecordings.java` recorded: what
//! 3.10.0's `deleteIndices` made of a state (before its reroute), against
//! what `delete_indices` makes of the same bytes.

use oss_stock_cluster_state::customs::common::Index;
use oss_stock_cluster_state::customs::graveyard::Graveyard;
use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_stock_metadata::delete_indices;
use oss_transport::version::WireVersion;

struct Case {
    name: String,
    before: Vec<u8>,
    indices: Vec<Index>,
    cap: usize,
    after: String,
    index: String,
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn cases() -> Vec<Case> {
    include_str!("fixtures/delete.txt")
        .lines()
        .map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            assert_eq!(parts.len(), 6, "{line}");
            let indices = parts[2]
                .split(',')
                .map(|named| {
                    let (name, uuid) = named.split_once('/').unwrap();
                    Index {
                        name: name.to_owned(),
                        uuid: uuid.to_owned(),
                    }
                })
                .collect();
            Case {
                name: parts[0].to_owned(),
                before: hex(parts[1]),
                indices,
                cap: parts[3].parse().unwrap(),
                after: parts[4].to_owned(),
                index: parts[5].to_owned(),
            }
        })
        .collect()
}

fn state(bytes: &[u8], registry: &CustomRegistry) -> ClusterState {
    let ctx = WireCtx::new(WireVersion::SHELL, registry).unwrap();
    ClusterState::from_bytes(bytes, &ctx).unwrap()
}

/// The date Java gave its newest tombstones, which `deleteIndices` takes
/// from the clock.
fn newest_tombstone(state: &ClusterState) -> i64 {
    state
        .metadata
        .customs
        .get("index-graveyard")
        .and_then(|c| c.as_any().downcast_ref::<Graveyard>())
        .and_then(|g| g.tombstones.last())
        .map_or(0, |t| t.delete_date_millis)
}

#[test]
fn every_recorded_delete_matches_java() {
    let registry = oss_stock_cluster_state::customs::registry();
    let cases = cases();
    assert_eq!(cases.len(), 25, "every recorded case is read");
    for case in cases {
        let before = state(&case.before, &registry);
        if let Some(java) = case.after.strip_prefix("ok:") {
            let java = state(&hex(java), &registry);
            let ours = delete_indices(&before, &case.indices, newest_tombstone(&java), case.cap)
                .unwrap_or_else(|e| panic!("{}: {e}", case.name));
            assert_eq!(ours, java, "{}", case.name);
            assert_ne!(ours, before, "{}: the delete changed the state", case.name);
        } else {
            let java = case.after.strip_prefix("err:").unwrap();
            let failure = delete_indices(&before, &case.indices, 0, case.cap)
                .err()
                .unwrap_or_else(|| panic!("{}: refused in Java", case.name));
            let mut ours = format!("{}:{}", failure.kind.java_class(), failure.message);
            if let Some(cause) = &failure.cause {
                ours.push_str(&format!("|{}:{}", cause.class, cause.message));
            }
            assert_eq!(ours, java, "{}", case.name);
            let index = failure
                .index
                .map_or_else(|| "-".to_owned(), |i| format!("{}/{}", i.name, i.uuid));
            assert_eq!(index, case.index, "{}", case.name);
        }
    }
}

/// The recordings tell Java's set order from the request's, so
/// `every_recorded_delete_matches_java` checks the port's order.
#[test]
fn the_recordings_tell_set_order_from_request_order() {
    for name in ["many", "crowded_bucket"] {
        tombstones_differ_from_request(name);
    }
}

fn tombstones_differ_from_request(name: &str) {
    let registry = oss_stock_cluster_state::customs::registry();
    let case = cases().into_iter().find(|c| c.name == name).unwrap();
    let java = state(&hex(case.after.strip_prefix("ok:").unwrap()), &registry);
    let graveyard = java
        .metadata
        .customs
        .get("index-graveyard")
        .and_then(|c| c.as_any().downcast_ref::<Graveyard>())
        .unwrap();
    let names: Vec<&str> = graveyard
        .tombstones
        .iter()
        .map(|t| t.index.name.as_str())
        .collect();
    let asked: Vec<&str> = case.indices.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names.len(), asked.len());
    assert_ne!(
        names, asked,
        "the guard is only as good as the orders differ"
    );
}

#[test]
fn a_snapshot_of_other_indices_or_of_an_index_gone_refuses_nothing() {
    use oss_stock_cluster_state::customs::snapshots::{IndexId, Snapshots};
    let registry = oss_stock_cluster_state::customs::registry();
    let case = cases()
        .into_iter()
        .find(|c| c.name == "snapshotting")
        .unwrap();
    let mut before = state(&case.before, &registry);
    let mut snapshots = before
        .customs
        .get("snapshots")
        .and_then(|c| c.as_any().downcast_ref::<Snapshots>())
        .cloned()
        .unwrap();
    let entry = &mut snapshots.entries[0];
    let covered = entry.indices[0].clone();
    entry.indices = vec![
        IndexId {
            name: "gone".to_owned(),
            ..covered.clone()
        },
        IndexId {
            name: "metrics".to_owned(),
            ..covered
        },
    ];
    before
        .customs
        .insert("snapshots".to_owned(), Box::new(snapshots));
    let logs: Vec<Index> = case
        .indices
        .into_iter()
        .filter(|i| i.name == "logs")
        .collect();
    assert_eq!(logs.len(), 1);
    assert!(delete_indices(&before, &logs, 1, case.cap).is_ok());
}
