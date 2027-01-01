//! The metadata plane on registers.
//!
//! What names exist and what they hold lives in the object store, one
//! register a name, and changes only by compare-and-swap, as in the Java
//! shell's `metadata` package: no cluster manager, no lock and no leader.
//! Rust and Java nodes on one bucket see the same names.
//!
//! - [`validate_index_or_alias`]: what a name may be before it becomes a key.
//! - [`DescriptorStore`]: create, read, update and delete an index's
//!   descriptor register, with tombstones keeping a deleted name's
//!   generations moving.
//! - [`DescriptorStore::create_alias`], [`DescriptorStore::update_alias`]
//!   and [`DescriptorStore::resolve`]: aliases in the same namespace, so a
//!   name is an index or an alias and resolving it is one read.
//! - [`AliasMutations`]: creating, changing and deleting an alias so every
//!   member's `aliased_by` hint names it before it is published, and a
//!   crashed writer's half-done change is recovered.
//! - [`DeleteMode::probe`]: whether a store's conditional delete can be
//!   trusted, asked of the store itself.
//! - [`DescriptorStore::sweep_tombstones`]: removing tombstones once their
//!   quarantine has passed, found from their hourly markers.
//! - [`ChangeStripes`]: a few registers every descriptor update and delete
//!   bumps, so a writer confirms many indexes unchanged with one read.
//! - [`DescriptorStore::list_page`] and [`DescriptorStore::names_with_prefix`]:
//!   the one enumeration of names, a bounded page at a time, and what an
//!   index pattern matches, at a cost set by its cap.
//! - [`RoutingCache`]: what routing may answer from a read up to a second
//!   old, forgotten on this node's own changes through
//!   [`DescriptorStore::on_changed`].
//! - [`ClusterConfig`]: an operator's persistent settings, one register a
//!   deployment, read and updated as the Java's `ClusterConfig`.
//! - [`PointInTimeStore`]: frozen views of an index, each a state register
//!   and an inventory marker that keeps its files, released, extended and
//!   expired by compare-and-swap.
//! - [`DocSet`]: index and component templates and ingest and search
//!   pipelines, a few documents each, named by one marker register and
//!   changed by one swap of it.
//! - [`DocSet::snapshot`] and [`DocSetCache`]: every document of a set at the
//!   cost of one marker read while it has not moved.
//! - [`IndexLifecycle`]: creating and deleting an index, idempotent on a
//!   retried create, and finishing a delete from the [`ReclaimQueue`] once a
//!   writer that missed it has stopped.

mod ad_checkpoint;
mod alerts;
mod alias_mutations;
mod alias_restore;
mod bitmap;
mod change_hook;
mod changes;
mod claim;
mod cluster_config;
mod commit_bytes;
mod commit_segments;
mod copy_checked;
mod descriptors;
mod directory;
mod doc_cache;
mod doc_set;
mod error;
mod follow_apply;
mod follow_bucket;
mod grow_buf;
mod lifecycle;
mod listing;
mod monitors;
mod names;
mod pit;
mod plugin_jobs;
mod plugin_state;
mod probe;
mod ranged_source;
mod registry_rev;
mod release_copy;
mod repositories;
mod routing;
mod schedule_registry;
mod snapshot_aliases;
mod snapshot_capture;
mod snapshot_on_disks;
mod snapshot_remove;
mod snapshot_restore;
mod snapshot_take;
mod snapshots;
mod stock_export;
mod stock_export_fence;
mod stock_export_take;
mod stock_fan;
pub use stock_fan::fan_out;
mod stock_delta;
mod stock_plan;
mod stock_read;
mod stock_records;
mod stock_restore;
mod sweep;

pub use ad_checkpoint::{CheckpointStore, Loaded, Written};
pub use alerts::Alerts;
pub use alias_mutations::{AliasAt, AliasClock, AliasMutations};
pub use change_hook::{
    ChangeHookGuard, TOPIC_SCHEDULES, TOPIC_SETTINGS, announce_change, announce_change_in,
    install_change_hook, set_change_hook,
};
pub use changes::{ChangeStripes, Snapshot};
pub use claim::Claim;
pub use cluster_config::{ClusterConfig, ConfigValue};
pub use commit_bytes::CommitCounts;
pub use commit_segments::{CommitSegments, SegmentSummary};
pub use descriptors::{
    BUCKET_MILLIS, CreateCheck, DEFAULT_QUARANTINE_MILLIS, DeleteMode, DescriptorStore, HeldAt,
    Listener, REAP_DEADLINE_MILLIS, REAP_HANDOFF_MILLIS, Resolution, SEALED_BY_OTHER, SLOT_SEALED,
    Target, UNTIL_MOVED,
};
pub use directory::{DEFAULT_MAX_AGE_MILLIS, Directory, Page};
pub use doc_cache::{DEFAULT_DOC_CACHE_BYTES, DocSetCache, DocSnapshot};
pub use doc_set::{DocSet, Put, Token};
pub use error::MetaError;
pub use follow_apply::{FollowCopy, Followed, Seen, ShardAt};
pub use follow_bucket::{LeaderBucket, NOT_A_MEMBER, digest as commit_digest};
pub use grow_buf::{Grow, GrowBuf};
pub use lifecycle::{
    DEFAULT_RECLAIM_DELAY_MILLIS, Deleted, HeadAt, IndexLifecycle, Purged, ReclaimQueue,
    ShardHeads, ShardPins, purge_shards,
};
pub use monitors::{MonitorDeleted, MonitorPut, Monitors, PutGuard, PutOutcome, PutRefusal};
pub use names::{MAX_NAME_BYTES, NameError, NameRule, validate_index_or_alias, validate_prefix};
pub use oss_format::{
    AliasMutation, AliasRecord, ChangeKind, ClusterSettings, DocKind, MAX_CLUSTER_SETTINGS_BYTES,
    MAX_DOC_BYTES, MAX_DOC_SET_MARKER_BYTES, MAX_DOCS, PitFile, PitShard, PointInTime, RELEASED,
    ReclaimIntent, SHARD_CAP, STRIPES, Setting, SettingsRefused, shard_base, shard_of,
};
pub use pit::{CaptureError, PitClock, PointInTimeStore, new_id};
pub use plugin_jobs::PluginJobStore;
pub use plugin_state::{PluginStateGuard, install_plugin_state, plugin_state};
pub use probe::PROBE_PREFIX;
pub use registry_rev::set_revs_default;
pub use release_copy::{CopiedShard, ReleaseCopy};
pub use repositories::{
    MAX_SNAPSHOT_MARKERS, Removal, RepositoryCleanup, RepositoryWriteError, RepositoryWriter,
};
pub use routing::{
    DEFAULT_ROUTING_CACHE_BYTES, DEFAULT_ROUTING_CACHE_MILLIS, DEFAULT_ROUTING_CACHE_PRUNE_ABOVE,
    RoutingCache,
};
pub use schedule_registry::{AlertRegistry, ScheduleRegistry, set_active_shards_default};
pub use snapshot_capture::DescribedIndex;
pub use snapshot_on_disks::{
    CAPTURE_TRIES, COMPACT_FENCE_MILLIS, COMPACT_RECHECK_MILLIS, MAX_SNAPSHOT_BLOB_BYTES,
    OnDisksBlob, OnDisksError, OnDisksUpload, PeerRanges, Uploaded, blobs_of, bucketed_capture,
    holders_of,
};
pub use snapshot_restore::{CopyBuffers, RestoreError, SnapshotRestorer};
pub use snapshot_take::{Reservation, SnapshotTaker, TakeError};
pub use snapshots::{
    MAX_REPOSITORIES, MAX_SNAPSHOT_STATUS_CANDIDATES, RestoreRead, SnapshotRead, SnapshotReadError,
    SnapshotReader, SnapshotStatusRecord,
};
pub use stock_delta::{DeltaTerm, StockLanding};
pub use stock_export::{ExportError, ExportTarget, ExportedFile};
pub use stock_export_take::{
    ExportBase, ExportIndex, ExportShard, ExportSnapshot, MAX_ATTEMPTS, Published,
    open_export_base, publish_snapshot,
};
pub use stock_plan::{
    MAX_FILE_ENTRIES, MAX_INDICES, MAX_SHARDS, PlannedIndex, StockLimits, StockPlan,
    StockPlanError, StockRules, load as stock_load, plan as stock_plan,
};
pub use stock_read::{MAX_BLOB_BYTES, MAX_INDEX_N_BYTES, StockReadError, StockRepo};
pub use stock_records::{
    MAX_STOCK_RECORD_BYTES, parse_stock_record, read_stock_record, stock_record_key,
};
pub use stock_restore::{Landed, StockShardCopy, StockSource};
pub use sweep::{MARKERS_PREFIX, Sweep, Swept};
