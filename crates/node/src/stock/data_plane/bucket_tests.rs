//! Tests of a stock member's bucket and its lease.

// ARITH: test deadlines a few seconds past now.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
use oss_cluster::{LeaseClock, SystemClock};
use oss_format::{NodeLease, NodeLogEpoch, lease_key};

use super::super::fence::{Fenced, Release};
use super::Bucket;
use crate::boot::NodeConfig;

const ID: &str = "member-id";
const EPHEMERAL: &str = "stock-ephemeral";
const ADVERTISE: &str = "127.0.0.1:9300";

fn config() -> Arc<NodeConfig> {
    Arc::new(
        NodeConfig::from_lookup(|key| match key {
            "OSS_STORE" => Some("fs".into()),
            "OSS_FS_ROOT" => Some(".".into()),
            "OSS_NODE_ID" => Some(ID.into()),
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
            _ => None,
        })
        .unwrap(),
    )
}

fn emulator() -> Arc<Emulator> {
    Arc::new(Emulator::new(1 << 30, 7))
}

fn open(store: &Arc<Emulator>) -> Bucket {
    Bucket::over(
        config(),
        Arc::clone(store) as Arc<dyn BlobStore>,
        (EPHEMERAL, ADVERTISE),
    )
    .unwrap()
}

/// The member's lease as stored, and its register generation.
fn stored(bucket: &Bucket) -> (NodeLease, u64) {
    let key = lease_key(&bucket.config.base, ID).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = bucket
        .registers
        .lease_state(&bucket.store)
        .read(&key, &mut buf)
        .unwrap()
        .unwrap();
    (NodeLease::parse(&buf[..read.len]).unwrap(), read.generation)
}

#[test]
fn a_bucket_enrols_the_members_lease_and_writes_only_its_registers() {
    let store = emulator();
    let before = SystemClock.now_millis();
    let bucket = open(&store);
    let (lease, _) = stored(&bucket);
    assert_eq!(lease.node_id, ID);
    assert_eq!(lease.ephemeral_id, EPHEMERAL);
    assert_eq!(lease.address, ADVERTISE);
    assert!(lease.node_log.is_empty());
    assert!(lease.roles().is_empty(), "no serverless role");
    // Numbered from the clock, so a number is never used twice once a
    // lease forgot its epochs or was pruned.
    let after = u64::try_from(SystemClock.now_millis()).unwrap();
    assert!((u64::try_from(before).unwrap()..=after).contains(&bucket.first_epoch));
    // The catalog is the projection: nothing of it is in the store, which
    // holds the lease and the members index that lists it,
    assert!(bucket.registers.catalog_elsewhere().is_some());
    // docs/specs/stock-ebs AC-1: the cluster register's record that the
    // bucket is a stock cluster's, and the fleet's digest, which the open's
    // fleet read writes as the only member (AC-13).
    assert_eq!(store.object_count(), 4);
    let index = oss_format::members_index_key(&bucket.config.base).unwrap();
    let digest = oss_format::lease_digest_key(&bucket.config.base).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let state = bucket.registers.lease_state(&bucket.store);
    assert!(state.read(&index, &mut buf).unwrap().is_some());
    assert!(state.read(&digest, &mut buf).unwrap().is_some());
}

#[test]
fn an_earlier_processs_epochs_are_kept_and_the_next_one_taken() {
    let store = emulator();
    let mut earlier = NodeLease::new(ID, "old", ADVERTISE, 0);
    earlier.node_log.push(NodeLogEpoch {
        epoch: 7,
        trim: 0,
        landed: 0,
    });
    let mut buf = vec![0u8; 1 << 16];
    let len = earlier.write(&mut buf).unwrap();
    let key = lease_key(&config().base, ID).unwrap();
    crate::meta_registers::MetaRegisters::default()
        .lease_state(&(Arc::clone(&store) as Arc<dyn BlobStore>))
        .create(&key, &buf[..len])
        .unwrap();
    let bucket = open(&store);
    assert!(bucket.first_epoch > 8, "the clock is far above epoch 7");
    let (lease, _) = stored(&bucket);
    assert_eq!(lease.ephemeral_id, EPHEMERAL);
    assert_eq!(
        lease.node_log.iter().map(|e| e.epoch).collect::<Vec<_>>(),
        vec![7]
    );
}

#[test]
fn the_lease_renews_when_due_and_lets_go_through_its_releaser() {
    let store = emulator();
    let bucket = open(&store);
    let released = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&released);
    let holding = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lease = bucket.lease(
        Box::new(move |why| seen.lock().unwrap().push(why)),
        Arc::clone(&holding),
    );
    assert!(lease.tick() <= Duration::from_secs(5));
    let held = || holding.load(std::sync::atomic::Ordering::Acquire);
    assert!(!held(), "nothing held before the fence holds");
    let (_, enrolled) = stored(&bucket);
    // Not due yet: no request.
    lease.renew_if_due(Instant::now());
    assert_eq!(stored(&bucket).1, enrolled);
    assert!(held(), "a renewal is asked for only while the fence holds");
    // A period later it renews.
    let later = Instant::now() + bucket.config.renew_every() * 2;
    lease.renew_if_due(later);
    let (renewed, generation) = stored(&bucket);
    assert!(generation > enrolled);
    assert_eq!(renewed.ephemeral_id, EPHEMERAL);
    assert!(!lease.take_revoked());
    lease.release(Release::NotListed);
    assert_eq!(*released.lock().unwrap(), vec![Release::NotListed]);
    assert!(!held(), "a release stops the writers' standing");
}

/// A fresh directory for a member's copies.
fn copy_dir(name: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("stock-bucket-{name}-{}-{n}", std::process::id()));
    // A run killed before its members dropped leaves its directories, and
    // a later process may get the same id: start from an empty one.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A member named `id`, serving ebs with a copy directory when `dir` is
/// given, as `stock::config` builds it.
fn member_config(id: &str, dir: Option<&std::path::Path>) -> Arc<NodeConfig> {
    let dir = dir.map(|d| d.to_string_lossy().into_owned());
    Arc::new(
        NodeConfig::from_lookup(|key| match key {
            "OSS_STORE" => Some("fs".into()),
            "OSS_FS_ROOT" => Some(".".into()),
            "OSS_NODE_ID" => Some(id.into()),
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
            "OSS_LOCAL_COPY_DIR" => dir.clone(),
            "OSS_LOCAL_COPY_BYTES" => Some("16777216".into()),
            "OSS_NODE_ATTR_ZONE" => Some("az1".into()),
            "OSS_EBS_COPY_CONFIRM"
            | "serverless.wal.node_log.quorum.replica.enabled"
            | "serverless.wal.node_log.quorum.enabled" => dir.as_ref().map(|_| "true".into()),
            _ => None,
        })
        .unwrap(),
    )
}

fn over(store: &Arc<Emulator>, config: Arc<NodeConfig>, ephemeral: &str) -> Bucket {
    Bucket::over(
        config,
        Arc::clone(store) as Arc<dyn BlobStore>,
        (ephemeral, ADVERTISE),
    )
    .unwrap()
}

// docs/specs/stock-ebs AC-3
#[test]
fn an_ebs_members_lease_names_its_zone_search_and_the_quorum_writer() {
    let store = emulator();
    let dir = copy_dir("lease");
    let bucket = over(&store, member_config(ID, Some(&dir)), EPHEMERAL);
    let (lease, _) = stored(&bucket);
    assert_eq!(lease.roles(), ["search"], "a holder of copies");
    assert_eq!(lease.zone(), Some("az1"));
    assert_eq!(lease.caps, oss_format::Caps::THIS_BUILD);
    assert!(
        lease.quorum_log,
        "its writer logs ebs shards to the quorum log"
    );
    // A hybrid member names no role and writes no quorum log.
    let plain = open(&emulator());
    let (lease, _) = stored(&plain);
    assert!(lease.roles().is_empty() && !lease.quorum_log);
    std::fs::remove_dir_all(dir).ok();
}

// docs/specs/stock-ebs AC-1
#[test]
fn a_later_members_open_reads_the_record_once_and_writes_it_never() {
    let store = emulator();
    let _first = open(&store);
    let register = crate::meta_registers::MetaRegisters::default()
        .cluster_config(Arc::clone(&store) as Arc<dyn BlobStore>, &config().base)
        .unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let recorded = register.read(&mut buf).unwrap().generation;
    assert_ne!(
        recorded,
        oss_blob::register::ABSENT_GENERATION,
        "the first open records"
    );
    let gets = store.meter().count(oss_blob::S3Op::Get);
    let puts = store.meter().count(oss_blob::S3Op::Put);
    let _second = over(&store, member_config("member-2", None), "e2");
    assert_eq!(
        register.read(&mut buf).unwrap().generation,
        recorded,
        "the record is written once in the bucket's life"
    );
    // The second open: the register once, the three reads an open made
    // before the record (its lease's epochs and the leases' index), and the
    // fleet read (AC-13): the index, the digest and both listed leases.
    assert_eq!(store.meter().count(oss_blob::S3Op::Get) - gets, 8);
    // Its writes: the lease, the index listing it and the digest.
    assert_eq!(store.meter().count(oss_blob::S3Op::Put) - puts, 3);
}

// docs/specs/stock-ebs AC-13
#[test]
fn a_member_knows_the_fleet_from_its_open() {
    let store = emulator();
    let _other = over(&store, member_config("member-2", None), "e2");
    let bucket = over(&store, member_config(ID, None), EPHEMERAL);
    // Promoted before its first period, a writer that knew only itself
    // would count no holder in another zone.
    assert!(
        bucket
            .membership
            .current()
            .iter()
            .any(|l| l.node_id == "member-2"),
        "the fleet is read at the open"
    );
}

// docs/specs/stock-ebs AC-16
#[test]
fn a_members_lease_tick_reads_the_fleet_once_the_state_lists_a_member_it_does_not_know() {
    let store = emulator();
    let bucket = over(&store, member_config(ID, None), EPHEMERAL);
    let listed = Arc::new(Mutex::new(vec![(ID.to_owned(), EPHEMERAL.to_owned())]));
    let state = Arc::clone(&listed);
    let lease = bucket
        .lease(
            Box::new(|_| {}),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .watching(Box::new(move || state.lock().unwrap().clone()));
    let now = Instant::now();
    let reads = || store.meter().count(oss_blob::S3Op::Get);
    // Every member listed is known: a tick within the period reads nothing.
    let before = reads();
    lease.renew_if_due(now);
    assert_eq!(reads(), before);
    // Another member starts and joins: the state lists it before the period.
    let _other = over(&store, member_config("member-2", None), "e2");
    listed
        .lock()
        .unwrap()
        .push(("member-2".to_owned(), "e2".to_owned()));
    lease.renew_if_due(now);
    assert!(
        bucket
            .membership
            .current()
            .iter()
            .any(|l| l.node_id == "member-2" && l.ephemeral_id == "e2"),
        "read once the state lists it"
    );
    // member-2 starts again within its earlier lease's lifetime, which the
    // view holds a live copy of: the new process is read all the same.
    let _again = over(&store, member_config("member-2", None), "e2-again");
    listed.lock().unwrap()[1] = ("member-2".to_owned(), "e2-again".to_owned());
    lease.renew_if_due(now);
    assert!(
        bucket
            .membership
            .current()
            .iter()
            .any(|l| l.node_id == "member-2" && l.ephemeral_id == "e2-again"),
        "a member started again is read"
    );
    // A member listed whose lease is never found is asked about once.
    listed
        .lock()
        .unwrap()
        .push(("member-3".to_owned(), "e3".to_owned()));
    lease.renew_if_due(now);
    let asked = reads();
    lease.renew_if_due(now);
    assert_eq!(reads(), asked, "the same unknown member is not read again");
}

// docs/specs/stock-ebs AC-4
#[test]
fn a_members_lease_tick_reads_the_fleet_once_a_period() {
    let store = emulator();
    let dir = copy_dir("tick");
    let bucket = over(&store, member_config(ID, Some(dir.as_path())), EPHEMERAL);
    // Another member enrols after this one.
    let _other = over(&store, member_config("member-2", None), "e2");
    let holding = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lease = bucket.lease(Box::new(|_| {}), holding);
    let seen = || {
        bucket
            .membership
            .current()
            .iter()
            .any(|l| l.node_id == "member-2")
    };
    assert!(!seen(), "enrolled before the other");
    let later = Instant::now() + bucket.config.refresh_every() * 2;
    lease.renew_if_due(later);
    assert!(seen(), "the fleet is read when the period is up");
    // Within the period, a tick asks the store nothing.
    let asked = store.meter().total();
    lease.renew_if_due(later + Duration::from_millis(1));
    assert_eq!(store.meter().total(), asked);
    std::fs::remove_dir_all(dir).ok();
}

// docs/specs/stock-ebs AC-7
#[test]
fn each_renewal_reports_whether_the_replica_takes_appends() {
    let store = emulator();
    let dir = copy_dir("flag");
    let bucket = over(&store, member_config(ID, Some(dir.as_path())), EPHEMERAL);
    let replica = Arc::new(
        oss_quorum_log::QuorumReplica::open(Box::new(
            oss_quorum_log::FsDisk::new(dir.join("journal")).unwrap(),
        ))
        .unwrap(),
    );
    let slot = crate::quorum_replica::ReplicaSlot::serving(replica);
    let lease = bucket
        .lease(
            Box::new(|_| {}),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .advertising(Arc::clone(&slot));
    let (enrolled, _) = stored(&bucket);
    assert!(!enrolled.quorum, "enrolled before the replica opened");
    let mut now = Instant::now();
    let mut renew = || {
        now += bucket.config.renew_every() * 2;
        lease.renew_if_due(now);
        stored(&bucket).0.quorum
    };
    assert!(renew(), "open: peers may pick it");
    slot.leave();
    assert!(!renew(), "leaving: no writer picks it again");
    std::fs::remove_dir_all(dir).ok();
}

// docs/specs/stock-ebs AC-11
#[test]
fn a_member_whose_copy_disk_is_lost_names_no_search_role_at_its_next_renewal() {
    let store = emulator();
    let dir = copy_dir("disk");
    let bucket = over(&store, member_config(ID, Some(dir.as_path())), EPHEMERAL);
    let lease = bucket.lease(
        Box::new(|_| {}),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let mut now = Instant::now();
    let mut roles = || {
        now += bucket.config.renew_every() * 2;
        lease.renew_if_due(now);
        stored(&bucket).0.roles().to_vec()
    };
    assert_eq!(roles(), ["search"]);
    // The disk the copies were on is gone, its mark with it.
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(roles().is_empty(), "no holder is picked on a lost disk");
}
