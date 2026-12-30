//! What the gateway allocator is told of the stock copies on this
//! member's disk.

use oss_stock_wire::shard::ShardId;
use oss_testkit::TempDir;

use super::super::super::data_plane::{Engine, OnDisk, Prepared};
use super::super::shard_state::{self, ShardState};
use super::super::state_file::STATE_DIR;
use super::super::tests::{assigned, bulk, index, shards, state};

fn other_uuid(shard: &ShardId) -> ShardId {
    let mut other = shard.clone();
    other.index.uuid = "another-uuid".to_owned();
    other
}

fn exception(answer: &oss_stock_wire::gateway::GatewayStartedShard) -> String {
    answer
        .store_exception
        .as_ref()
        .and_then(|e| e.exception.message.clone())
        .unwrap_or_default()
}

#[test]
fn a_primary_restarted_here_is_answered_with_its_allocation_id_and_files() {
    let root = TempDir::new("stock-on-disk-primary");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    let shard = &copy.shard;
    assert_eq!(engine.started(shard), None, "nothing written yet");
    assert_eq!(engine.listing(shard), None);
    engine.open(&state(), &copy).unwrap();
    bulk(&engine, vec![index("1", 1), index("2", 2)]);
    let open = engine.started(shard).expect("held");
    assert_eq!(open.allocation_id.as_deref(), Some("a0"));
    assert!(open.primary && open.store_exception.is_none());
    assert!(engine.listing(shard).is_some(), "listed while open");
    engine.close(shard);

    // A restart: a new member over the same disk.
    let again = shards(&root);
    let answer = again.started(shard).expect("on disk");
    assert_eq!(answer.allocation_id.as_deref(), Some("a0"));
    assert!(answer.primary);
    assert!(answer.store_exception.is_none(), "{}", exception(&answer));
    let listing = again.listing(shard).expect("listed");
    assert_eq!(&listing.shard, shard);
    assert_eq!(listing.snapshot.num_docs, 2, "the close flushed both");
    assert!(!listing.snapshot.files.is_empty());
    assert!(
        listing
            .snapshot
            .commit_user_data
            .iter()
            .any(|(k, _)| k == "history_uuid")
    );
    assert!(listing.leases.is_empty());

    // Another incarnation of the index's name holds nothing here.
    assert_eq!(again.started(&other_uuid(shard)), None);
    assert_eq!(again.listing(&other_uuid(shard)), None);
}

#[test]
fn a_primary_whose_files_do_not_open_is_answered_with_why() {
    let root = TempDir::new("stock-on-disk-broken");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    let shard = &copy.shard;
    engine.open(&state(), &copy).unwrap();
    engine.close(shard);
    let dir = engine.dir(shard);
    std::fs::remove_dir_all(dir.join("index")).unwrap();
    std::fs::create_dir_all(dir.join("index")).unwrap();
    let again = shards(&root);
    let answer = again.started(shard).expect("on disk");
    assert_eq!(answer.allocation_id.as_deref(), Some("a0"));
    assert!(
        exception(&answer).contains("no segments* file"),
        "{answer:?}"
    );
    assert_eq!(again.listing(shard), None);

    // A state that does not read: why, and no copy named.
    let states = dir.join(STATE_DIR);
    std::fs::write(states.join("state-9.st"), b"not a state").unwrap();
    let answer = again.started(shard).expect("answered");
    assert_eq!(answer.allocation_id, None);
    assert!(exception(&answer).contains("failed to load started shards"));
    assert_eq!(again.listing(shard), None);
}

#[test]
fn a_replica_writes_its_state_when_its_recovery_starts() {
    let root = TempDir::new("stock-on-disk-replica");
    let engine = shards(&root);
    let copy = assigned(false, "peer recovery", "r1");
    // No primary answers these recoveries; the state is written first.
    let prepared = engine.prepare(&state(), &copy);
    assert!(matches!(prepared, Prepared::Pending | Prepared::Failed(_)));
    let written = shard_state::read(&engine.dir(&copy.shard)).unwrap();
    assert_eq!(
        written,
        Some(ShardState {
            primary: false,
            index_uuid: copy.shard.index.uuid.clone(),
            allocation_id: Some("r1".to_owned()),
        })
    );
    // A replica's files are checked as a primary's: the manager may choose
    // it as the primary. This one's recovery never wrote a file.
    let answer = shards(&root).started(&copy.shard).expect("on disk");
    assert!(!answer.primary);
    assert_eq!(answer.allocation_id.as_deref(), Some("r1"));
    assert!(!exception(&answer).is_empty(), "{answer:?}");
}

#[test]
fn a_state_directory_in_the_way_fails_the_open_and_the_recovery() {
    let root = TempDir::new("stock-on-disk-unwritable");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    engine.close(&copy.shard);
    // A file where the state directory goes.
    let states = engine.dir(&copy.shard).join(STATE_DIR);
    std::fs::remove_dir_all(&states).unwrap();
    std::fs::write(&states, b"in the way").unwrap();
    let again = shards(&root);
    let why = again
        .open(&state(), &assigned(true, "existing store recovery", "a0"))
        .unwrap_err();
    // The leases persisted under it are read first, as Java's engine
    // opens.
    assert!(why.contains("retention leases"), "{why}");
    assert!(again.slot(&copy.shard).is_none());
    let replica = assigned(false, "peer recovery", "r1");
    assert!(
        matches!(again.prepare(&state(), &replica), Prepared::Failed(w) if w.contains("shard state"))
    );
}

#[test]
fn a_primary_reopened_here_starts_from_the_leases_it_persisted_and_lists_them() {
    use oss_stock_engine::seqno::{RetentionLease, RetentionLeases};

    let root = TempDir::new("stock-on-disk-leases");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    let shard = &copy.shard;
    engine.open(&state(), &copy).unwrap();
    engine.close(shard);
    let lease = |id: &str, source: &str| RetentionLease::new(id, 4, 7, source).unwrap();
    let persisted = RetentionLeases::new(
        3,
        9,
        vec![
            lease("peer_recovery/elsewhere", "peer recovery"),
            lease("a-user", "ccr"),
        ],
    )
    .unwrap();
    super::super::lease_state::write(&engine.dir(shard), &persisted).unwrap();
    assert!(
        shards(&root).listing(shard).unwrap().leases.is_empty(),
        "a copy only on disk lists none"
    );

    let again = shards(&root);
    again
        .open(&state(), &assigned(true, "existing store recovery", "a0"))
        .unwrap();
    let listed = again.listing(shard).expect("listed").leases;
    assert!(
        listed.iter().any(|l| l.id == "peer_recovery/elsewhere"
            && l.retaining_sequence_number == 4
            && l.source == "peer recovery"),
        "{listed:?}"
    );
    assert!(
        listed.iter().all(|l| l.source == "peer recovery"),
        "only peer-recovery leases are listed: {listed:?}"
    );
    // A primary's leases are its tracker's.
    let slot = again.slot(shard).unwrap();
    super::super::shards::lock(&slot)
        .with_primary(|_, group| {
            group
                .tracker_mut()
                .add_retention_lease("peer_recovery/added", 5, "peer recovery", 1)
                .unwrap();
        })
        .unwrap();
    let listed = again.listing(shard).expect("listed").leases;
    assert!(
        listed.iter().any(|l| l.id == "peer_recovery/added"),
        "{listed:?}"
    );
}

#[test]
fn a_copy_whose_lease_file_does_not_read_does_not_open() {
    let root = TempDir::new("stock-on-disk-bad-leases");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    let shard = &copy.shard;
    engine.open(&state(), &copy).unwrap();
    engine.close(shard);
    let states = engine.dir(shard).join(STATE_DIR);
    std::fs::write(states.join("retention-leases-3.st"), b"not leases").unwrap();
    let why = shards(&root)
        .open(&state(), &assigned(true, "existing store recovery", "a0"))
        .unwrap_err();
    assert!(why.contains("retention leases"), "{why}");
}
