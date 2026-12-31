//! What the writer role of an assembled node is built on, and the role
//! built from it.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_mem::MemoryBudget;
use oss_writer::log::NodeLogCommitter;

use crate::assemble_config::Config;
use crate::writer::{Incarnation, Routes, ShardNames, ShardOpener, WriterRole};

/// The reclaim drain, present when the node serves index admin.
#[cfg(feature = "coordinator")]
pub type Drain = Option<crate::index_delete::DrainTimer>;
/// The reclaim drain, absent on a node without index admin.
#[cfg(not(feature = "coordinator"))]
pub type Drain = Option<()>;

/// What the writer role is built on.
pub struct Writer {
    /// The node's one write log.
    pub committer: Arc<NodeLogCommitter>,
    /// Which indexes exist and who owns a shard this node does not hold.
    pub routes: Arc<dyn Routes>,
    /// What opens a shard a write names and the node does not hold yet.
    pub opener: Option<Arc<dyn ShardOpener>>,
    /// The names the committer's admission finds a shard's head by, shared
    /// with it; none, and the role keeps its own.
    pub names: Option<Arc<ShardNames>>,
    /// Confirms an open shard's index is still the incarnation it was
    /// opened for, at most once a window.
    pub incarnation: Option<(Arc<dyn Incarnation>, Duration)>,
    /// Bucket members' heads and commits; none when buckets are off.
    pub buckets: Option<Arc<crate::writer::BucketWiring>>,
}

/// The writer role over `writer`, publishing to `store` and configured as
/// `config` says: hibernation, give-back, commit logging, and the opener,
/// names, incarnation check and buckets `writer` brings.
pub(crate) fn role(
    config: &Config,
    store: &Arc<dyn BlobStore>,
    budget: &MemoryBudget,
    writer: Writer,
) -> Arc<WriterRole> {
    let mut publishing = config.publishing(Arc::clone(store));
    if let Some(buckets) = writer.buckets {
        publishing = publishing.with_buckets(buckets);
    }
    // ALLOC: startup only.
    let mut role = WriterRole::new(writer.committer, writer.routes)
        .with_publishing(publishing)
        .with_hibernation(config.hibernate_after_millis)
        .with_give_back(config.give_back_after_millis);
    role.configure(config, budget);
    if config.commit_logged.writes() {
        let _ = role.log_commits(Duration::from_millis(config.publish_tick_millis));
    }
    if let Some(opener) = writer.opener {
        role = role.with_opener(opener);
    }
    if let Some(names) = writer.names {
        role = role.with_names(names);
    }
    if let Some((check, window)) = writer.incarnation {
        role = role.with_incarnation(check, window);
    }
    // Every writer reads the seals of the migration targets it holds.
    role.set_migration_seals(Arc::clone(store), config.base.clone());
    // Every writer refuses writes into slots its map freezes moving away.
    role.set_slot_freezes(Arc::clone(&config.live.clusters));
    Arc::new(role)
}
