//! The janitor's two seams over a dead node's write log and a shard's
//! published commit, read from the store.
//!
//! The janitor never depends on the writer, so what it needs of a log (fence
//! its epochs, name what they hold, delete a range) and of a commit (whether
//! it holds everything the log does) comes in through [`NodeLogs`] and
//! [`Commits`]; this implements them over the writer's log reader.
//!
//! Ported from `ShardSettlement.collectNodeLog`'s reads (the fences, the
//! headers' shard names, the commit's local checkpoint).

use std::collections::BTreeMap;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::state::StateStore;
use oss_format::{NodeLogEpoch, ShardKey, ShardRef};
use oss_janitor::JanitorError;
use oss_janitor::node_log::{Commits, Committed, FencedLog, FencedQuorumLog, NodeLogs, QuorumLogs};
use oss_writer::bucket::{BucketStore, ManifestWrite};
use oss_writer::log::{NodeLogStore, NodeLogTakeover};
use oss_writer::takeover::{LogClass, Predecessors, commit_checkpoint, member_checkpoint};

use super::predecessors::lease_epochs;
use crate::meta_registers::MetaRegisters;

fn log_error(e: impl std::fmt::Display) -> JanitorError {
    // ALLOC: error path; one message.
    JanitorError::Log(e.to_string())
}

/// Dead nodes' write logs, fenced as node `fenced_by` at `term`.
pub struct StoreNodeLogs {
    store: Arc<dyn BlobStore>,
    leases: Arc<dyn StateStore>,
    base: String,
    fenced_by: String,
    term: i64,
    shared: Option<Arc<Predecessors>>,
}

impl StoreNodeLogs {
    /// Logs under `base` in `store`, fenced by node `fenced_by` at `term`
    /// (recorded in each fence for diagnosis), each checked against the
    /// lease in the home `registers` keeps leases in.
    #[must_use]
    pub fn new(
        registers: &MetaRegisters,
        store: Arc<dyn BlobStore>,
        base: &str,
        fenced_by: &str,
        term: i64,
    ) -> Self {
        Self {
            leases: registers.lease_state(&store),
            store,
            // ALLOC: two names, once a node.
            base: base.to_owned(),
            fenced_by: fenced_by.to_owned(),
            term,
            shared: None,
        }
    }

    /// Fences through `predecessors`, the readers the node's takes and its
    /// proactive pass share, so a dead node's log is fenced once however it
    /// is reached.
    #[must_use]
    pub fn sharing(mut self, predecessors: Arc<Predecessors>) -> Self {
        self.shared = Some(predecessors);
        self
    }

    /// Drops the shared reader of `node` once its log is collected, so a
    /// node that returns under the same id is read afresh.
    pub fn forget(&self, node: &str) {
        if let Some(shared) = &self.shared {
            shared.forget(node);
        }
    }

    fn log(&self, node: &str) -> Result<NodeLogStore, JanitorError> {
        NodeLogStore::new(Arc::clone(&self.store), self.base.clone(), node).map_err(log_error)
    }
}

/// A fenced log: what the takeover reader found, and for a quorum log the
/// generation of the register read its fence took (what is judged).
pub(super) struct Fenced(pub(super) Arc<NodeLogTakeover>, pub(super) Option<u64>);

impl FencedLog for Fenced {
    fn named(&self) -> Result<Vec<ShardKey>, JanitorError> {
        self.0
            .named()
            .map(|named| named.into_iter().collect())
            .map_err(log_error)
    }

    fn max_seq_no_of(&self, shard: &ShardKey) -> Result<i64, JanitorError> {
        self.0.max_seq_no_of(shard).map_err(log_error)
    }

    fn ends(&self) -> Result<BTreeMap<u64, u64>, JanitorError> {
        self.0.ends().map_err(log_error)
    }
}

impl FencedQuorumLog for Fenced {
    fn forget(&self) -> Result<bool, JanitorError> {
        let Some(judged) = self.1 else {
            return Err(JanitorError::Log(
                "a quorum log fenced at no register read".into(),
            ));
        };
        self.0
            .forget_fenced(judged)
            .map(|forgot| forgot.is_some())
            .map_err(log_error)
    }
}

impl QuorumLogs for StoreNodeLogs {
    fn fence(&self, node: &str) -> Result<Box<dyn FencedQuorumLog + '_>, JanitorError> {
        let reader = match &self.shared {
            Some(shared) => shared.of_class(node, LogClass::Quorum).map_err(log_error)?,
            None => None,
        };
        let Some(takeover) = reader else {
            return Err(JanitorError::Log(
                "this node reads no quorum write log".into(),
            ));
        };
        // A reader kept from an earlier take or try: the register may have
        // moved since its fence.
        takeover.refresh().map_err(log_error)?;
        takeover.fence_all().map_err(log_error)?;
        // Taken once, here: a take sharing the reader may fence it afresh
        // while this judgment runs, and the forget must be refused then.
        let judged = takeover.fenced_generation();
        Ok(Box::new(Fenced(takeover, judged)))
    }
}

impl NodeLogs for StoreNodeLogs {
    fn fence(
        &self,
        node: &str,
        epochs: &[NodeLogEpoch],
    ) -> Result<Box<dyn FencedLog + '_>, JanitorError> {
        if let Some(shared) = &self.shared
            && let Some(takeover) = shared.of_naming(node, epochs).map_err(log_error)?
        {
            takeover.fence_all().map_err(log_error)?;
            return Ok(Box::new(Fenced(takeover, None)));
        }
        let leases = Arc::clone(&self.leases);
        let base = self.base.clone();
        // ALLOC: one name, once a log fenced.
        let again = node.to_owned();
        let takeover = NodeLogTakeover::rereading(
            self.log(node)?,
            epochs.to_vec(),
            &self.fenced_by,
            self.term,
            Box::new(move || Ok(lease_epochs(leases.as_ref(), &base, &again)?.unwrap_or_default())),
        );
        takeover.fence_all().map_err(log_error)?;
        Ok(Box::new(Fenced(Arc::new(takeover), None)))
    }

    fn delete_range(&self, node: &str, epoch: u64, from: u64, to: u64) -> Result<(), JanitorError> {
        self.log(node)?
            .delete_range(epoch, from, to)
            .map_err(log_error)
    }
}

/// Shards' published commits, read from their registers.
pub struct StoreCommits {
    store: Arc<dyn BlobStore>,
    /// The commit registers: the object store's own, or the deployment's
    /// register store.
    registers: Arc<dyn StateStore>,
    buckets: BucketStore,
    base: String,
}

impl StoreCommits {
    /// Commits under `base` in `store`, their registers in `registers`.
    #[must_use]
    pub fn new(registers: &MetaRegisters, store: Arc<dyn BlobStore>, base: &str) -> Self {
        Self {
            buckets: registers.buckets(Arc::clone(&store), base, ManifestWrite::Json),
            registers: registers.shard_state(&store),
            store,
            // ALLOC: one name, once a node.
            base: base.to_owned(),
        }
    }
}

impl Commits for StoreCommits {
    fn committed(
        &self,
        index: &str,
        uuid: &str,
        bucket: Option<&str>,
        shard: u32,
    ) -> Result<Committed, JanitorError> {
        let at = ShardRef { index, uuid, shard };
        let store = self.store.as_ref();
        let found = match bucket {
            Some(bucket) => member_checkpoint(store, &self.buckets, &self.base, bucket, &at),
            None => commit_checkpoint(self.registers.as_ref(), store, &self.base, &at),
        };
        Ok(match found.map_err(log_error)? {
            None => Committed::Absent,
            Some(checkpoint) => Committed::Commit(checkpoint),
        })
    }
}
