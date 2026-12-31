//! What an opener that implements only `open` answers for the rest of the
//! contract.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardHead, ShardKey, ShardRef};
use oss_mem::{BudgetConfig, MemoryBudget};
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};

use super::super::super::{Routes, WriterRole};
use super::{OpenRefused, ShardOpener};

/// Opens nothing, and implements nothing else.
struct Bare;

impl ShardOpener for Bare {
    fn open(&self, _: &WriterRole, _: &IndexInfo, _: u32) -> Result<(), OpenRefused> {
        Err(OpenRefused::from("never here".to_owned()))
    }
}

struct Nowhere;

impl Routes for Nowhere {
    fn index(&self, _: &str) -> Option<IndexInfo> {
        None
    }
    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }
    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        Vec::new()
    }
}

struct Lease;
impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}
impl ShardAdmission for Lease {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

fn role() -> WriterRole {
    let blobs = Arc::new(Emulator::new(1 << 24, 4)) as Arc<dyn BlobStore>;
    let log = NodeLogStore::new(blobs, "", "contract").expect("log");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        1,
        Box::new(Lease),
        Box::new(Lease),
        CommitterConfig {
            window: Duration::ZERO,
            ..Default::default()
        },
    ));
    WriterRole::new(committer, Arc::new(Nowhere))
}

// ALLOC: test data.
fn info() -> IndexInfo {
    IndexInfo {
        name: "logs".to_owned(),
        uuid: "logs-uuid".to_owned(),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::of_settings(b"{}"),
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

#[test]
fn a_refusal_prints_its_reason_and_names_no_holder() {
    let refused = OpenRefused::from("held elsewhere".to_owned());
    assert_eq!(refused.to_string(), "held elsewhere");
    assert_eq!(refused.holder, None);
    let opened = Bare.open(&role(), &info(), 0).expect_err("never here");
    assert_eq!(opened.reason, "never here");
}

#[test]
fn an_opener_with_no_heads_seals_gives_back_and_hands_over_nothing() {
    let at = ("logs", "logs-uuid", 0);
    assert_eq!(
        Bare.seal(at, 1, true).expect_err("no heads"),
        "this node's opener keeps no shard heads"
    );
    assert!(!Bare.give_back("logs", "logs-uuid", 0, 1));
    assert!(Bare.hand_over_read(at, 1, "n2").is_none());
    assert!(Bare.ephemeral_id().is_none());
}

#[test]
fn an_opener_with_no_heads_takes_no_handed_shard() {
    let role = role();
    assert_eq!(Bare.open_handed(&role, &info(), 0), Ok(false));
    let head = ShardHead {
        index: "logs".to_owned(),
        shard: 0,
        term: 1,
        owner_node_id: None,
        owner_ephemeral_id: None,
        lease_expires_at_millis: 0,
        index_uuid: None,
        writers: Vec::new(),
        sealed: false,
    };
    assert_eq!(
        Bare.open_handed_as(&role, &info(), 0, head, Some(3)),
        Ok(false)
    );
}

#[test]
fn an_opener_that_reads_no_store_keeps_no_standby() {
    let role = role();
    let budget = MemoryBudget::new(&BudgetConfig::new(1 << 20));
    let at = ShardRef {
        index: "logs",
        uuid: "logs-uuid",
        shard: 0,
    };
    assert!(
        Bare.standby(&at, (&budget, 1 << 10))
            .expect("answers")
            .is_none()
    );
    assert!(
        Bare.standby_on_disks(&role, &at, (&budget, 1 << 10), Some("n1"))
            .expect("answers")
            .is_none()
    );
}
