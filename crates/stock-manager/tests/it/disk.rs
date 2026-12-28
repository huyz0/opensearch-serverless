use std::cell::Cell;
use std::rc::Rc;

use oss_stock_cluster_state::custom::CustomRegistry;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::SplitShardsMetadata;
use oss_stock_cluster_state::{ClusterState, Map, SettingValue, Settings};
use oss_stock_manager::disk::empty_state;
use oss_stock_manager::disk::format::{INDEX_PREFIX, MANIFEST, index_file};
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, DiskPersistedState, Files, MemFiles, PersistError,
    PersistedState,
};

use crate::support::{config, node, state, value};

const LIMIT: usize = 1 << 20;

fn open(files: MemFiles) -> Result<DiskPersistedState<MemFiles>, PersistError> {
    DiskPersistedState::open(files, CustomRegistry::empty(), LIMIT, "opensearch", || {
        "fresh-node".into()
    })
}

fn index(name: &str, uuid: &str, version: i64) -> IndexMetadata {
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
fn with_indices(version: i64, indices: &[IndexMetadata]) -> ClusterState {
    let local = node("n1", true);
    let voters = config(&["n1"]);
    let mut accepted = state(1, version, &local, &voters, &voters, version);
    for index in indices {
        accepted
            .metadata
            .indices
            .insert(index.name.clone(), index.clone());
    }
    accepted
}

fn index_files(files: &MemFiles) -> Vec<String> {
    // LIST: files in memory, never the object store.
    files
        .list()
        .expect("listed")
        .into_iter()
        .filter(|name| name.starts_with(INDEX_PREFIX))
        .collect()
}

/// What a restart keeps: the state less its routing and nodes.
fn kept(state: &ClusterState) -> ClusterState {
    let mut kept = empty_state(&state.cluster_name);
    kept.version = state.version;
    kept.state_uuid = state.state_uuid.clone();
    kept.metadata = state.metadata.clone();
    kept
}

#[test]
fn a_fresh_disk_starts_empty_with_a_new_node_id() {
    let disk = open(MemFiles::default()).expect("opened");
    assert_eq!(disk.node_id(), "fresh-node");
    assert_eq!(disk.current_term(), 0);
    assert_eq!(disk.last_accepted(), &empty_state("opensearch"));
    assert_eq!(disk.files().writes(), 0, "opening writes nothing");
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
    assert_eq!(disk.files().writes(), 3, "two indices and the manifest");

    disk.set_last_accepted(with_indices(2, &[a.clone(), b.clone()]))
        .expect("same indices");
    assert_eq!(disk.files().writes(), 4, "the manifest alone");

    let b2 = index("b", "ub", 2);
    disk.set_last_accepted(with_indices(3, &[a.clone(), b2.clone()]))
        .expect("b changed");
    assert_eq!(
        disk.files().writes(),
        6,
        "b at its new version and the manifest"
    );
    let mut expected = vec![index_file(&a), index_file(&b2)];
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
    assert_eq!(reopened.files().writes(), 7);
}

#[test]
fn a_deleted_index_loses_its_file() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, &[a.clone(), index("b", "ub", 1)]))
        .expect("first");
    disk.set_last_accepted(with_indices(2, std::slice::from_ref(&a)))
        .expect("b deleted");
    assert_eq!(index_files(disk.files()), vec![index_file(&a)]);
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
        .write_durable(&index_file(&index("b", "ub", 1)), b"anything")
        .expect("written");
    let reopened = open(files).expect("reopened");
    assert_eq!(index_files(reopened.files()), vec![index_file(&a)]);
    assert_eq!(reopened.last_accepted().metadata.indices.len(), 1);
}

#[test]
fn a_damaged_file_is_refused() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, std::slice::from_ref(&a)))
        .expect("first");
    let files = disk.into_files();

    for name in [MANIFEST.to_owned(), index_file(&a)] {
        let mut bytes = files.read(&name).expect("read").expect("present");
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x40;
        let mut damaged = files.clone();
        damaged.damage(&name, bytes.clone());
        assert!(open(damaged).is_err(), "a flipped bit in {name}");

        bytes.truncate(3);
        let mut torn = files.clone();
        torn.damage(&name, bytes);
        assert!(open(torn).is_err(), "a torn {name}");
    }

    // Another index's intact file under a's name.
    let b = index("b", "ub", 1);
    let mut swapped = files.clone();
    swapped.damage(
        &index_file(&a),
        oss_stock_manager::disk::format::write_index(&b, LIMIT).expect("encoded"),
    );
    let error = open(swapped).err().expect("refused");
    assert!(error.message.contains("does not hold"), "{}", error.message);

    let mut missing = files.clone();
    missing.remove(&index_file(&a)).expect("removed");
    let error = open(missing).err().expect("refused");
    assert!(error.message.contains("missing"), "{}", error.message);
}

#[test]
fn an_index_too_large_for_the_limit_is_refused_and_poisons() {
    let mut disk = DiskPersistedState::open(
        MemFiles::default(),
        CustomRegistry::empty(),
        64,
        "opensearch",
        || "n".into(),
    )
    .expect("opened");
    assert!(
        disk.set_last_accepted(with_indices(1, &[index("a", "ua", 1)]))
            .is_err()
    );
    assert!(disk.set_current_term(1).is_err(), "poisoned");
    assert_eq!(disk.current_term(), 0);
}

/// Files that fail every write while the shared flag is set.
#[derive(Default, Clone)]
struct Failing {
    files: MemFiles,
    fail: Rc<Cell<bool>>,
}

impl Files for Failing {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, PersistError> {
        self.files.read(name)
    }

    fn write_durable(&mut self, name: &str, bytes: &[u8]) -> Result<(), PersistError> {
        if self.fail.get() {
            return Err(PersistError {
                message: "disk full".into(),
            });
        }
        self.files.write_durable(name, bytes)
    }

    fn remove(&mut self, name: &str) -> Result<(), PersistError> {
        self.files.remove(name)
    }

    fn list(&self) -> Result<Vec<String>, PersistError> {
        // LIST: files in memory, never the object store.
        self.files.list()
    }
}

fn open_failing(files: Failing) -> DiskPersistedState<Failing> {
    DiskPersistedState::open(files, CustomRegistry::empty(), LIMIT, "opensearch", || {
        "n".into()
    })
    .expect("opened")
}

#[test]
fn a_failed_write_keeps_the_old_values_and_poisons_until_reopened() {
    let failing = Failing::default();
    let fail = Rc::clone(&failing.fail);
    let mut disk = open_failing(failing);
    disk.set_current_term(1).expect("term");
    let accepted = with_indices(1, &[index("a", "ua", 1)]);
    disk.set_last_accepted(accepted.clone()).expect("state");

    fail.set(true);
    assert!(disk.set_current_term(2).is_err());
    assert_eq!(disk.current_term(), 1);
    fail.set(false);
    assert!(
        disk.set_current_term(2).is_err(),
        "poisoned after a failure"
    );
    assert!(
        disk.set_last_accepted(with_indices(2, &[index("a", "ua", 2)]))
            .is_err()
    );
    assert_eq!(disk.last_accepted(), &accepted);

    let mut disk = open_failing(disk.into_files());
    assert_eq!(disk.current_term(), 1, "the failed term never reached disk");
    fail.set(true);
    assert!(
        disk.set_last_accepted(with_indices(2, &[index("a", "ua", 2)]))
            .is_err()
    );
    fail.set(false);
    let disk = open_failing(disk.into_files());
    assert_eq!(
        disk.last_accepted(),
        &kept(&accepted),
        "the old manifest stands"
    );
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
