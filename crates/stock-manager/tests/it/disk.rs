use oss_stock_cluster_state::custom::{Custom, CustomRegistry};
use oss_stock_cluster_state::customs;
use oss_stock_cluster_state::customs::repositories::{Repositories, Repository};
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::{SplitShardsMetadata, StringMap};
use oss_stock_cluster_state::metadata::template::IndexTemplateMetadata;
use oss_stock_cluster_state::{ClusterState, GenericValue, Map, SettingValue, Settings};
use oss_stock_manager::disk::empty_state;
use oss_stock_manager::disk::format::{INDEX_PREFIX, index_file};
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, DiskPersistedState, Files, MemFiles, PersistError,
    PersistedState,
};

use crate::support::{config, node, state, value};

pub(crate) const LIMIT: usize = 1 << 20;

pub(crate) fn open(files: MemFiles) -> Result<DiskPersistedState<MemFiles>, PersistError> {
    DiskPersistedState::open(files, CustomRegistry::empty(), LIMIT, "opensearch", || {
        "fresh-node".into()
    })
}

pub(crate) fn index(name: &str, uuid: &str, version: i64) -> IndexMetadata {
    IndexMetadata {
        name: name.into(),
        version,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: 0,
        settings: Settings(
            [
                ("index.uuid".to_owned(), SettingValue::String(uuid.into())),
                (
                    "index.number_of_shards".to_owned(),
                    SettingValue::String("1".into()),
                ),
            ]
            .into_iter()
            .collect(),
        ),
        mappings: Map::new(),
        aliases: Map::new(),
        custom_data: Map::new(),
        in_sync_allocation_ids: Map::new(),
        rollover_infos: Map::new(),
        system: false,
        context: None,
        ingestion_paused: None,
        split_shards: SplitShardsMetadata::default(),
        primary_terms: [(0, 1)].into_iter().collect(),
    }
}

/// A test state at `version` holding `indices`.
pub(crate) fn with_indices(version: i64, indices: &[IndexMetadata]) -> ClusterState {
    let local = node("n1", true);
    let voters = config(&["n1"]);
    let mut accepted = state(1, version, &local, &voters, &voters, version);
    for index in indices {
        accepted
            .metadata
            .indices
            .insert_shared(index.name.clone(), index.clone());
    }
    accepted
}

pub(crate) fn index_files(files: &MemFiles) -> Vec<String> {
    // LIST: files in memory, never the object store.
    files
        .list()
        .expect("listed")
        .into_iter()
        .filter(|name| name.starts_with(INDEX_PREFIX))
        .collect()
}

/// What a restart keeps: the state less its routing and nodes, and its
/// metadata in the gateway form, without transient settings or hashes.
pub(crate) fn kept(state: &ClusterState) -> ClusterState {
    let mut kept = empty_state(&state.cluster_name);
    kept.version = state.version;
    kept.state_uuid = state.state_uuid.clone();
    let hashes = kept.metadata.hashes_of_consistent_settings.clone();
    kept.metadata = state.metadata.clone();
    kept.metadata.transient_settings = Settings::default();
    kept.metadata.hashes_of_consistent_settings = hashes;
    kept
}

#[test]
fn a_fresh_disk_starts_empty_with_a_new_node_id() {
    let disk = open(MemFiles::default()).expect("opened");
    assert_eq!(disk.node_id(), "fresh-node");
    assert_eq!(disk.current_term(), 0);
    assert_eq!(disk.last_accepted(), &empty_state("opensearch"));
    assert_eq!(disk.files().writes(), 1, "the node id is written at once");
    let reopened = DiskPersistedState::open(
        disk.into_files(),
        CustomRegistry::empty(),
        LIMIT,
        "opensearch",
        || panic!("the node id was kept"),
    )
    .expect("reopened");
    assert_eq!(reopened.node_id(), "fresh-node");
    assert_eq!(reopened.files().writes(), 1, "reopening writes nothing");
}

#[test]
fn term_and_state_survive_a_restart_and_the_node_id_is_kept() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let accepted = with_indices(3, &[index("a", "ua", 2), index("b", "ub", 5)]);
    disk.set_current_term(7).expect("term");
    disk.set_last_accepted(accepted.clone()).expect("state");

    let reopened = DiskPersistedState::open(
        disk.into_files(),
        CustomRegistry::empty(),
        LIMIT,
        "opensearch",
        || panic!("a kept node id is never drawn again"),
    )
    .expect("reopened");
    assert_eq!(reopened.node_id(), "fresh-node");
    assert_eq!(reopened.current_term(), 7);
    assert_eq!(reopened.last_accepted(), &kept(&accepted));
    assert_eq!(value(reopened.last_accepted()), 3);
}

#[test]
fn a_term_change_rewrites_the_manifest_alone() {
    let mut disk = open(MemFiles::default()).expect("opened");
    disk.set_last_accepted(with_indices(1, &[index("a", "ua", 1)]))
        .expect("state");
    let before = disk.files().writes();
    disk.set_current_term(2).expect("term");
    assert_eq!(disk.files().writes(), before + 1);
}

#[test]
fn only_indices_at_a_new_version_are_written() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    let b = index("b", "ub", 1);
    disk.set_last_accepted(with_indices(1, &[a.clone(), b.clone()]))
        .expect("first");
    assert_eq!(disk.files().writes(), 4, "two indices and the manifest");

    disk.set_last_accepted(with_indices(2, &[a.clone(), b.clone()]))
        .expect("same indices");
    assert_eq!(disk.files().writes(), 5, "the manifest alone");

    let b2 = index("b", "ub", 2);
    disk.set_last_accepted(with_indices(3, &[a.clone(), b2.clone()]))
        .expect("b changed");
    assert_eq!(
        disk.files().writes(),
        7,
        "b at its new version and the manifest"
    );
    let mut expected = vec![index_file(&a, 1), index_file(&b2, 1)];
    expected.sort();
    assert_eq!(
        index_files(disk.files()),
        expected,
        "b's old file is removed"
    );

    // A restart knows what is on disk, and writes nothing again.
    let mut reopened = open(disk.into_files()).expect("reopened");
    reopened
        .set_last_accepted(with_indices(4, &[a, b2]))
        .expect("after restart");
    assert_eq!(reopened.files().writes(), 8);
}

#[test]
fn a_deleted_index_loses_its_file() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, &[a.clone(), index("b", "ub", 1)]))
        .expect("first");
    disk.set_last_accepted(with_indices(2, std::slice::from_ref(&a)))
        .expect("b deleted");
    assert_eq!(index_files(disk.files()), vec![index_file(&a, 1)]);
}

#[test]
fn files_a_crash_left_unnamed_are_removed_at_open() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, std::slice::from_ref(&a)))
        .expect("first");
    let mut files = disk.into_files();
    // The crash wrote b's file and died before the manifest.
    files
        .write_durable(&index_file(&index("b", "ub", 1), 1), b"anything")
        .expect("written");
    let reopened = open(files).expect("reopened");
    assert_eq!(index_files(reopened.files()), vec![index_file(&a, 1)]);
    assert_eq!(reopened.last_accepted().metadata.indices.len(), 1);
}

#[test]
fn the_state_takes_the_cluster_name_it_is_opened_with() {
    let mut disk = open(MemFiles::default()).expect("opened");
    disk.set_last_accepted(with_indices(1, &[])).expect("state");
    let reopened = DiskPersistedState::open(
        disk.into_files(),
        CustomRegistry::empty(),
        LIMIT,
        "renamed",
        || "n".into(),
    )
    .expect("reopened");
    assert_eq!(reopened.last_accepted().cluster_name, "renamed");
}

#[test]
fn a_new_term_writes_every_index_again_even_at_the_same_version() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, std::slice::from_ref(&a)))
        .expect("term 1");
    // A new manager publishes other metadata at the version term 1 used.
    let mut other = a.clone();
    other
        .settings
        .0
        .insert("index.other".into(), SettingValue::String("yes".into()));
    let mut next = with_indices(2, std::slice::from_ref(&other));
    next.metadata.coordination.term = 2;
    disk.set_last_accepted(next.clone()).expect("term 2");
    assert_eq!(index_files(disk.files()), vec![index_file(&other, 2)]);

    let reopened = open(disk.into_files()).expect("reopened");
    assert_eq!(reopened.last_accepted(), &kept(&next));
}

#[test]
fn the_gateway_form_keeps_templates_and_customs_and_drops_api_only_parts() {
    let registry = customs::registry();
    let mut disk = DiskPersistedState::open(
        MemFiles::default(),
        registry.clone(),
        LIMIT,
        "opensearch",
        || "n".into(),
    )
    .expect("opened");
    let mut accepted = with_indices(1, &[index("a", "ua", 1)]);
    accepted.metadata.transient_settings = Settings(
        [("t".to_owned(), SettingValue::String("1".into()))]
            .into_iter()
            .collect(),
    );
    accepted.metadata.hashes_of_consistent_settings = StringMap(GenericValue::Map {
        tag: 9,
        entries: vec![("k".into(), GenericValue::String("h".into()))],
    });
    accepted.metadata.templates.insert(
        "t1".into(),
        IndexTemplateMetadata {
            name: "t1".into(),
            order: 3,
            patterns: vec!["logs-*".into()],
            settings: Settings::default(),
            mappings: Map::new(),
            aliases: Map::new(),
            version: Some(7),
        },
    );
    let repositories: Box<dyn Custom> = Box::new(Repositories {
        repositories: vec![Repository {
            name: "backup".into(),
            kind: "fs".into(),
            settings: Settings::default(),
            generation: 4,
            pending_generation: 5,
            crypto: None,
        }],
    });
    accepted
        .metadata
        .customs
        .insert("repositories".into(), repositories);
    disk.set_last_accepted(accepted.clone()).expect("state");

    let files = disk.into_files();
    let reopened =
        DiskPersistedState::open(files.clone(), registry, LIMIT, "opensearch", || "n".into())
            .expect("reopened");
    let restored = reopened.last_accepted();
    assert_eq!(restored, &kept(&accepted));
    assert!(restored.metadata.transient_settings.0.is_empty());
    assert_eq!(restored.metadata.templates.len(), 1);
    assert_eq!(restored.metadata.customs.len(), 1);

    let error = open(files).err().expect("a registry without the custom");
    assert!(error.message.contains("repositories"), "{}", error.message);
}

#[test]
fn coordination_runs_over_the_disk_and_a_restart_keeps_its_vote() {
    let local = node("n1", true);
    let voters = config(&["n1"]);
    let disk = open(MemFiles::default()).expect("opened");
    let mut coordination = CoordinationState::new(local.clone(), disk, DefaultElectionStrategy);
    let initial = state(0, 0, &local, &voters, &voters, 42);
    coordination
        .set_initial_state(initial.clone())
        .expect("bootstrapped");
    let join = coordination
        .handle_start_join(&local, 1)
        .expect("start join");
    assert!(coordination.handle_join(&join).expect("joined"));

    let disk = open(coordination.into_persisted().into_files()).expect("reopened");
    assert_eq!(disk.current_term(), 1);
    assert_eq!(value(disk.last_accepted()), 42);
    let mut restarted = CoordinationState::new(local.clone(), disk, DefaultElectionStrategy);
    assert!(
        restarted.handle_start_join(&local, 1).is_err(),
        "a restarted node never votes twice in a term"
    );
}
