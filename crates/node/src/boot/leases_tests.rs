use std::sync::Arc;

use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobStore, Emulator};
use oss_cluster::{LeaseClock, SystemClock};
use oss_format::{NodeLease, NodeLogEpoch, lease_key};

use super::membership;
use crate::boot::NodeConfig;
use crate::meta_registers::MetaRegisters;

fn config() -> NodeConfig {
    NodeConfig::from_lookup(|key| match key {
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(".".into()),
        "OSS_NODE_ID" => Some("n1".into()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
        _ => None,
    })
    .unwrap()
}

/// The lease an earlier process of `n1` left, naming epoch 7.
fn earlier() -> Vec<u8> {
    let mut lease = NodeLease::new("n1", "old", "a", 0);
    lease.node_log.push(NodeLogEpoch {
        epoch: 7,
        trim: 0,
        landed: 0,
    });
    let mut buf = vec![0u8; 1 << 16];
    let len = lease.write(&mut buf).unwrap();
    buf.truncate(len);
    buf
}

#[test]
fn a_restarted_node_finds_its_epochs_where_its_leases_are_kept() {
    let config = config();
    let key = lease_key(&config.base, "n1").unwrap();
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(16 << 20, 3));
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    state.create(&key, &earlier()).unwrap();
    let registers = MetaRegisters::held_in(Arc::clone(&state));

    let (made, inherited) = membership((&config, &registers), &blob, &clock, 4).unwrap();
    assert_eq!(inherited.iter().map(|e| e.epoch).collect::<Vec<_>>(), [7]);
    assert!(Arc::ptr_eq(made.state(), &state));

    // Over the bucket the same node finds none: the lease is not there.
    let (_, none) = membership((&config, &MetaRegisters::default()), &blob, &clock, 4).unwrap();
    assert!(none.is_empty());
}
