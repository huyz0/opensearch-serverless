//! Tests of a stock member's bucket and its lease.

// ARITH: test deadlines a few seconds past now.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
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
fn a_bucket_enrols_the_members_lease_and_writes_nothing_else() {
    let store = emulator();
    let bucket = open(&store);
    let (lease, _) = stored(&bucket);
    assert_eq!(lease.node_id, ID);
    assert_eq!(lease.ephemeral_id, EPHEMERAL);
    assert_eq!(lease.address, ADVERTISE);
    assert!(lease.node_log.is_empty());
    assert!(lease.roles().is_empty(), "no serverless role");
    assert_eq!(bucket.first_epoch, 1);
    // The catalog is the projection: nothing of it is in the store, which
    // holds the lease and the members index that lists it.
    assert!(bucket.registers.catalog_elsewhere().is_some());
    assert_eq!(store.object_count(), 2);
    let index = oss_format::members_index_key(&bucket.config.base).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let state = bucket.registers.lease_state(&bucket.store);
    assert!(state.read(&index, &mut buf).unwrap().is_some());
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
    assert_eq!(bucket.first_epoch, 8);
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
