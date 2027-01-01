use oss_stock_cluster_state::customs::common::{ShardId, Snapshot, SnapshotId};
use oss_stock_cluster_state::customs::in_progress::Restore;

use oss_stock_cluster_state::customs::data_streams::DataStream;

use super::*;

#[test]
fn an_index_has_a_parent_only_among_the_streams_it_backs() {
    let mut streams = DataStreams::default();
    streams.data_streams.insert(
        "s".to_owned(),
        DataStream {
            name: "s".to_owned(),
            timestamp_field: "@timestamp".to_owned(),
            indices: vec![index("b1"), index("b2")],
            generation: 2,
        },
    );
    assert_eq!(parent(&streams, "b1").map(|s| s.name.as_str()), Some("s"));
    assert!(parent(&streams, "plain").is_none());
}

#[test]
fn restores_end_as_java_computes_their_overall_state() {
    assert_eq!(overall([3, 2].into_iter()), RESTORE_FAILURE);
    assert_eq!(overall([2, 2].into_iter()), RESTORE_SUCCESS);
    assert_eq!(overall([3, 1].into_iter()), RESTORE_STARTED);
    assert_eq!(overall([0, 3].into_iter()), RESTORE_STARTED);
    assert_eq!(overall(std::iter::empty()), RESTORE_SUCCESS);
}

fn index(name: &str) -> Index {
    Index {
        name: name.to_owned(),
        uuid: format!("{name}-uuid"),
    }
}

#[test]
fn a_graveyard_is_made_when_there_is_none_and_kept_to_its_cap() {
    let mut customs: Map<String, Box<dyn Custom>> = Map::new();
    bury(&mut customs, &[index("a"), index("b")], 7, 500);
    let graveyard = typed::<Graveyard>(&customs).unwrap();
    assert_eq!(graveyard.tombstones.len(), 2);
    assert!(
        graveyard
            .tombstones
            .iter()
            .all(|t| t.delete_date_millis == 7)
    );
    bury(&mut customs, &[index("c")], 8, 2);
    let names: Vec<&str> = typed::<Graveyard>(&customs)
        .unwrap()
        .tombstones
        .iter()
        .map(|t| t.index.name.as_str())
        .collect();
    assert_eq!(names, vec!["b", "c"], "the oldest purged first");
}

fn restores(states: &[(&str, u8)]) -> Map<String, Box<dyn Custom>> {
    let mut shards = Map::new();
    for (i, (name, state)) in states.iter().enumerate() {
        shards.insert(
            ShardId {
                index: index(name),
                id: i32::try_from(i).unwrap(),
            },
            ShardRestore {
                node_id: Some("n".to_owned()),
                state: *state,
                reason: None,
            },
        );
    }
    let mut entries = Map::new();
    entries.insert(
        "r".to_owned(),
        Restore {
            snapshot: Snapshot {
                repository: "repo".to_owned(),
                id: SnapshotId {
                    name: "s".to_owned(),
                    uuid: "u".to_owned(),
                },
            },
            state: RESTORE_STARTED,
            indices: vec![],
            shards,
        },
    );
    let mut customs: Map<String, Box<dyn Custom>> = Map::new();
    customs.insert(Restores::NAME.to_owned(), Box::new(Restores { entries }));
    customs
}

#[test]
fn a_restore_untouched_by_the_delete_is_left_as_it_was() {
    let mut customs = restores(&[("kept", RESTORE_STARTED)]);
    let before = typed::<Restores>(&customs).cloned().unwrap();
    fail_restores(&mut customs, &[index("gone")]);
    assert_eq!(typed::<Restores>(&customs).unwrap(), &before);
    let mut none: Map<String, Box<dyn Custom>> = Map::new();
    fail_restores(&mut none, &[index("gone")]);
    assert!(none.is_empty());
}

#[test]
fn a_deleted_index_fails_its_restoring_shards() {
    let mut customs = restores(&[("gone", RESTORE_STARTED), ("kept", RESTORE_SUCCESS)]);
    fail_restores(&mut customs, &[index("gone")]);
    let entry = typed::<Restores>(&customs)
        .unwrap()
        .entries
        .get("r")
        .unwrap()
        .clone();
    assert_eq!(entry.state, RESTORE_FAILURE);
    let (_, failed) = entry.shards.iter().next().unwrap();
    assert_eq!(
        failed,
        &ShardRestore {
            node_id: None,
            state: RESTORE_FAILURE,
            reason: Some("index was deleted".to_owned()),
        }
    );
}
