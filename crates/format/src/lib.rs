//! The Java serverless shell's blob formats.
//!
//! Readers for the blobs a shard's storage is made of, ported from the shell
//! so Rust and Java nodes read the same bucket. From a few register values,
//! every segment file of a shard's latest commit maps to a blob key and a
//! range, with no LIST:
//!
//! 1. the descriptor register `indices/<index>` gives the index's uuid
//!    ([`DescriptorRecord`]);
//! 2. the commit register `segments/<index>#<uuid>#<shard>/manifest` gives the
//!    commit ([`CommitManifest`]);
//! 3. [`ShardRef::resolve`] turns each file's recorded location into a key
//!    and range ([`FileExtent`]).
//!
//! The headers of segment blobs ([`SegmentBlobHeader`]) and node packs
//! ([`NodePackHeader`]) describe the same ranges again, for checking a blob or
//! opening one without its manifest. Pure parsing over byte slices: no I/O,
//! and nothing borrowed from the input is copied unless it holds an escape.
//! Metadata writers write what they read: [`IndexRecord`] and [`Tombstone`]
//! are a name register's whole value, written back byte for byte as the
//! shell's Jackson writes it, into the caller's buffer; so is an
//! [`AliasRecord`]. A delete's [`ReclaimIntent`] is written as the Java
//! writes it and read as leniently. [`ClusterSettings`]
//! reads the cluster config register as the Java's `Settings` reads it, and
//! writes the flat form that reads back the same. A node's [`NodeLease`],
//! the members index and the [`LeaseDigest`] are read and written byte for
//! byte as the shell's `NodeLease` and `LeaseDigest` (`members`).
//!
//! A node's write log is read and written as the shell's `NodeLogBlob`
//! and `WalRecord` write it: [`node_log_format::encode`] lays a window's
//! [`WalRecord`]s out as one blob, [`node_log_format::decode`] reads a
//! slot's header or fence, and [`slice_records`] reads one shard's records.
//!
//! A bucketed index's commit is in its bucket's manifest register: [`parse_bucket_member`]
//! reads one member's entry from it. [`IndexDescriptor::shard`] refuses a
//! bucketed descriptor ([`FormatError::NotFollowable`]); a reader follows it
//! through the bucket manifest instead.

mod ad_checkpoint;
mod alert_set;
mod alias_record;
mod bucket_manifest;
mod change_stripe;
mod cluster_settings;
mod descriptor;
mod directory;
mod doc_set;
mod error;
mod field_bounds;
mod geo_bounds;
mod holdings;
mod holdings_pending;
mod holdings_summary;
mod index_record;
mod json;
mod json_write;
mod key_owner;
mod keys;
mod knn_model;
mod location;
mod log_ensemble;
mod manifest;
mod manifest_holders;
mod members;
mod monitor_index;
mod mutf8;
mod node_lease;
mod node_log;
mod node_pack;
mod node_pack_ledger;
mod pack_index;
mod pack_retired;
mod pack_seed;
mod pack_sidecar;
mod plugin_jobs;
mod point_in_time;
mod pruning_digest;
mod reclaim_intent;
mod register;
mod registry_rev;
mod repository_record;
mod restore_mark;
mod schedule_registry;
mod segment_blob;
mod shard_head;
mod slot_map;
mod smile;
mod snapshot_aliases;
mod snapshot_global_state;
mod snapshot_keys;
mod snapshot_pins;
mod snapshot_record;
mod snapshot_restore;
mod snapshot_state;
mod snapshot_write;
mod stock;
mod storage_mode;
mod tombstone;
mod transport_secret;
mod unit_layout;
mod verdicts;
mod wal_record;

pub use ad_checkpoint::{
    ChunkRef, MAX_CHECKPOINT_CHUNK_BYTES, MAX_CHECKPOINT_CHUNKS, MAX_CHECKPOINT_MARKER_BYTES,
    MAX_MARKER_NODE_BYTES, Marker, checkpoint_chunk_key, checkpoint_marker_key,
};
pub use alert_set::{MAX_ALERT_SET_BYTES, alert_set_key, check_alert_set};
pub use alias_record::{ALIAS_DISCRIMINATOR, AliasMutation, AliasRecord};
pub use bucket_manifest::{
    BUCKET_OPEN_PREFIX, BUCKETS_PREFIX, BucketEntry, BucketManifest, BucketMember,
    MAX_BUCKET_ID_LENGTH, MAX_BUCKET_MEMBERS, ManifestCodec, bucket_manifest_key, bucket_open_key,
    encode_open, parse_member as parse_bucket_member, parse_open, plain_bucket_manifest,
    plain_bucket_manifest_length,
};
pub use change_stripe::{
    ChangeKind, ChangeStripe, KEPT, KEPT_PENDING, MAX_CHANGE_STRIPE_BYTES, MAX_ENTRY_NAME_BYTES,
    STRIPES, StripeEntry, stripe_of,
};
pub use cluster_settings::{
    ClusterSettings, KNN_EF_SEARCH, MAX_CLUSTER_SETTINGS_BYTES, Setting, SettingsRefused,
};
pub use descriptor::{DescriptorRecord, IndexDescriptor, TOMBSTONE_PREFIX};
pub use directory::{
    LOG_LEN, MAX_ROOT_BYTES, MOVED_CONTENT, MOVED_ENTRY, Root, SHARD_BITS, SHARD_CAP, SHARD_COUNT,
    directory_root_key, shard_base, shard_of,
};
pub use doc_set::{
    DocKind, DocSetMarker, MAX_DOC_BYTES, MAX_DOC_NAME_BYTES, MAX_DOC_SET_MARKER_BYTES, MAX_DOCS,
    MAX_MODEL_BYTES, MAX_PLUGIN_STATE_BYTES, MAX_REPORT_DEFINITIONS, doc_content_key,
    doc_set_marker_key,
};
pub use error::FormatError;
pub use field_bounds::{
    FieldBounds, KeywordBound, MAX_ABSENT_FIELDS, MAX_BOUND_BYTES, MAX_FIELD_BOUNDS_BYTES,
};
pub use geo_bounds::{GeoBound, GeoRange, MAX_GEO_BYTES, MAX_GEO_FIELDS};
pub use holdings::{
    HOLDINGS_CHUNKS, HOLDINGS_PREFIX, HoldingsChunk, MAX_EPHEMERAL_BYTES, MAX_HOLDING_INDEX,
    MAX_HOLDING_NAME, check_ephemeral, check_holding_index, check_holding_line, check_holding_name,
    decode_holdings_chunk, decode_holdings_owner, encode_holdings_chunk, holding_index,
    holding_key, holding_line, holdings_chunk_key, holdings_owner_key, holdings_owner_too_long,
};
pub use holdings_pending::{
    MAX_PENDING, PendingRepair, decode_pending_repairs, encode_pending_repairs, pending_repairs_key,
};
pub use holdings_summary::{
    CHUNK_WORDS, ChunkBits, decode_holdings_summary, encode_holdings_summary, holdings_summary_key,
};
pub use index_record::{
    EBS_FORMAT, EMPTY_SETTINGS, IndexRecord, MAX_SHARDS, NameRecord, PLAIN_FORMAT, ROUTING_SHARDS,
    SHARED_ROUTING_SHARDS,
};
pub use key_owner::index_of_key;
pub use keys::{
    CHANGES_PREFIX, CLUSTER_CONFIG_KEY, DESCRIPTORS_PREFIX, FileExtent, MANIFEST, MARKERS_PREFIX,
    NODE_LOG_PREFIX, POINT_IN_TIME_STATES_PREFIX, POINTS_IN_TIME_PREFIX, RECLAIM_PREFIX, ShardRef,
    TRANSPORT_SECRET_KEY, change_stripe_key, cluster_config_key, descriptor_key, looks_like_an_id,
    node_log_key, node_pack_key, point_in_time_key, point_in_time_state_key, reclaim_intent_key,
    split_view_tag, tag_view, tombstone_marker_key, transport_secret_key,
};
pub use knn_model::{
    MAX_BLOB_BYTES as MAX_MODEL_BLOB_BYTES, ModelEncoder, ModelHeader, ModelSpace, ModelView,
    PQ_ENTRIES, encode as encode_model, parse as parse_model,
};
pub use location::{FileLocation, NODE_PACK_PREFIX};
pub use log_ensemble::{
    EnsembleEpoch, EnsembleFragment, EnsembleReplica, EnsembleState, LogEnsemble,
    MAX_ENSEMBLE_BYTES, MAX_ENSEMBLE_EPOCHS, MAX_ENSEMBLE_NUMBER, MAX_EPOCH_FRAGMENTS,
    MAX_FRAGMENT_REPLICAS, check_log_ensemble, decode_log_ensemble, encode_log_ensemble,
    log_ensemble_key,
};
pub use manifest::{
    CommitManifest, MAX_HOLDERS, ManifestEntry, ManifestFile, encode as encode_manifest,
    encode_with_digest as encode_manifest_with_digest,
    encode_with_docs as encode_manifest_with_docs, with_holders as manifest_with_holders,
};
pub use members::{
    LEASE_PREFIX, LeaseDigest, MAX_NODE_ID_BYTES, MEMBERS_PREFIX, check_node_id, decode_digest,
    decode_members, encode_digest, encode_members, lease_digest_key, lease_key, members_index_key,
};
pub use monitor_index::{
    MAX_DELEGATE_REFS, MAX_DELEGATES, MAX_MONITOR_BYTES, MAX_MONITOR_ID_BYTES,
    MAX_MONITOR_INDEX_BYTES, MAX_MONITORS, MAX_SCHEDULE_BYTES, MonitorEntry, MonitorIndex,
    monitor_content_key, monitor_index_key,
};
pub use node_lease::{
    Caps, CopiesShort, DiskClass, DrainPhase, EbsHealth, EbsNamed, MAX_EBS_UUIDS, MAX_LEASE_BYTES,
    MAX_SHORT_UUIDS, NodeLease, NodeLogEpoch, java_order,
};
pub use node_log::{
    EncodedNodeLog, NodeLogEntry, NodeLogFence, NodeLogHeader, OrdinalRange, ShardBatch, ShardKey,
    Slice, SliceRecords, slice_records, trim_below, with_ordinal,
};
pub use node_pack::{Block, EncodedPack, NodePackHeader, PlannedBlock, encode as encode_node_pack};
pub use node_pack_ledger::{NodePackLedger, PackEpoch, encode as encode_pack_ledger};
pub use pack_index::{INDEX_SLOTS, PackIndex, pack_index_key, pack_index_slot};
pub use pack_retired::{PackRetired, pack_retired_key};
pub use pack_seed::{PackSeed, pack_seed_key};
pub use pack_sidecar::{
    MAX_SIDECAR_EPOCHS, ORDINALS_PER_EPOCH, PackSidecar, SIDECAR_EPOCH_BYTES, SidecarEpoch,
};
pub use plugin_jobs::{
    MAX_JOB_ID_BYTES, MAX_PLUGIN_JOBS, MAX_PLUGIN_JOBS_BYTES, PluginJobs, plugin_jobs_key_in,
};
pub use point_in_time::{MAX_POINT_IN_TIME_BYTES, PitFile, PitShard, PointInTime, RELEASED};
pub use pruning_digest::{
    DigestBound, DigestField, DigestType, MAX_DIGEST_FIELDS, PruningDigest, lower_float,
    upper_float,
};
pub use reclaim_intent::{
    MAX_RECLAIM_INTENT_BYTES, ReclaimIntent, reclaim_bucket, reclaim_bucket_start,
};
pub use register::{GENERATION_BYTES, Register};
pub use registry_rev::{MAX_REV_BYTES, RegistryRevs, registry_rev_key_in};
pub use repository_record::{MAX_REPOSITORY_RECORD_BYTES, NATIVE_TYPE, RepositoryRecord};
pub use restore_mark::{RESTORING_KEY, RESTORING_WHY, is_restoring, mark_restoring};
pub use schedule_registry::{
    ALERTING_NAMESPACE, MAX_REGISTRY_ENTRIES, MAX_REGISTRY_SHARD_BYTES, MAX_TENANT_ID_BYTES,
    REGISTRY_SHARDS, RUN_CLAIM_BYTES, RegistryShard, check_tenant_id, decode_run_claim,
    encode_run_claim, registry_active_key_in, registry_in_use_key_in, registry_shard_key,
    registry_shard_key_in, registry_shard_of, run_claim_key, run_claim_key_in,
};
pub use segment_blob::{
    SegmentBlobHeader, SegmentFile, blob_order as segment_blob_order,
    encode_header as encode_segment_header,
};
pub use shard_head::{MAX_SHARD_HEAD_BYTES, MAX_WRITERS, ShardHead};
pub use slot_map::{
    ClusterValues, Gate as SlotGate, MAX_CLUSTER_ID_BYTES, MAX_CLUSTERS, MAX_RANGES,
    MAX_SEPARATOR_BYTES, ORIGINS_KEY, Origins, Placement, SELF_KEY, SLOTS, SLOTS_KEY, SlotMap,
    check_cluster_id, judge as judge_cluster_values, slot_of, tenant_key,
};
pub use smile::{Limits as SmileLimits, from_json as smile_from_json, to_json as smile_to_json};
pub use snapshot_aliases::{AliasCapture, MAX_ALIAS_NAME_BYTES, MAX_ALIASES};
pub use snapshot_global_state::{GlobalState, MAX_GLOBAL_STATE_BYTES, Scalar, StateSet};
pub use snapshot_keys::{
    repository_key, sha256_hex, snapshot_legacy_key, snapshot_marker_prefixes, snapshot_state_key,
    snapshot_state_key_of_hash,
};
pub use snapshot_pins::{MAX_SNAPSHOT_RECORD_BYTES, snapshot_pinned_indexes};
pub use snapshot_record::{SnapshotIndex, SnapshotSummary, visit_snapshot_file_totals};
pub use snapshot_restore::{RestoreIndex, RestoreShard};
pub use snapshot_state::SnapshotState;
pub use snapshot_write::{IndexCapture, ShardCapture, SnapshotDraft};
pub use stock::{
    DocOrder as MirrorDocOrder, EnvelopeLimits as StockEnvelopeLimits,
    LandingRecord as StockLandingRecord, LandingState as StockLandingState,
    MAX_ALIASES as STOCK_MAX_ALIASES, MAX_CHUNKS as STOCK_MAX_CHUNKS, MAX_FILES as STOCK_MAX_FILES,
    MAX_INDICES as STOCK_MAX_INDICES, MAX_LANDING_BYTES as STOCK_MAX_LANDING_BYTES,
    MAX_POINTER_BYTES as MIRROR_MAX_POINTER_BYTES, MAX_RETIRED as MIRROR_MAX_RETIRED,
    MAX_SETTINGS as STOCK_MAX_SETTINGS, MIRROR_TYPES, MirrorOrder, MirrorPointer,
    NewFile as StockNewFile, NewIndex as StockNewIndex, NewIndexMetadata as StockNewIndexMetadata,
    NewSnapshot as StockNewSnapshot, NewSnapshotInfo as StockNewSnapshotInfo,
    RepositoryData as StockRepositoryData, ShardGeneration as StockShardGeneration, StockFile,
    StockFileCheck, StockIndex, StockIndexMetadata, StockNative, StockRefusal, StockShardSnapshot,
    StockSnapshot, StockSnapshotInfo, VERSION_ID as STOCK_VERSION_ID,
    checksum_string as stock_checksum_string,
    default_routing_shards as stock_default_routing_shards, from_json as stock_blob_from_json,
    global_metadata_json as stock_global_metadata_json,
    index_metadata_json as stock_index_metadata_json, is_blob_name, lucene_version_of,
    mirror_body_key, mirror_body_matches, shard_snapshot_json as stock_shard_snapshot_json,
    snapshot_info_json as stock_snapshot_info_json, to_json as stock_blob_to_json,
    verified_body as stock_verified_body,
};
pub use storage_mode::{EngineCaps, STORAGE_MODE_KEY};
pub use tombstone::{MAX_TOMBSTONE_BYTES, Tombstone, tombstone_bucket, tombstone_bucket_start};
pub use verdicts::{
    MAX_VERDICTS, MAX_VERDICTS_BYTES, MAX_WHO_BYTES, Verdict, decode_verdicts, encode_verdicts,
    verdicts_key,
};

/// Node pack format constants and the header-length probe.
pub mod node_pack_format {
    pub use crate::node_pack::{
        MAGIC, MAX_HEADER_BYTES, PREFIX_BYTES, VERSION, VERSION_UUID_ONLY, header_end,
    };
}

/// Node write-log blob format constants, the header-length probe, and the
/// encoders and decoder.
pub mod node_log_format {
    pub use crate::node_log::{
        FENCE_MAGIC, MAX_HEADER_BYTES, MAX_SLICE_BYTES, PREFIX_BYTES, QUORUM_VERSION,
        RECORDS_MAGIC, VERSION, decode, decode_quorum, encode, encode_fence, encode_quorum,
        header_end,
    };
}

/// Segment blob format constants and the header-length probe.
pub mod segment_blob_format {
    pub use crate::segment_blob::{MAGIC, MAX_FILES, MAX_HEADER_BYTES, PREFIX_BYTES, header_end};
}

/// Commit manifest limits.
pub mod manifest_format {
    pub use crate::manifest::MAX_FILES;
}
pub use transport_secret::{MAX_TRANSPORT_SECRET_BYTES, TransportSecret};
pub use unit_layout::{MAX_UNIT_LAYOUT_BYTES, ShardMode, UnitLayoutRecord, UnitRecord};
pub use wal_record::{
    EncodedWalRecord, MATCH_ANY, UNASSIGNED_PRIMARY_TERM, UNASSIGNED_SEQ_NO, WalRecord,
};

/// Independent access restriction stored in the index settings by REST close.
/// Opening removes this key without lifting any manually configured blocks.
pub const CLOSED_KEY: &str = "index.serverless.closed";

/// Marks an index sealed for a slot move in its settings: the catalog
/// refuses every change of an index whose stored record holds it, so a node
/// whose map is behind cannot change what the move copied. Only the seal
/// route writes it.
pub const SLOT_SEALED_KEY: &str = "index.serverless.slot_sealed";

/// The slot move whose seal an index holds, beside [`SLOT_SEALED_KEY`]: the
/// move's id, written and cleared with the seal by the seal route when the
/// seal names a move. A move's automatic retire deletes only copies its own
/// seal names, so a seal left from another move, or set with no move named,
/// is never retired by it.
pub const SEALED_BY_MOVE_KEY: &str = "index.serverless.sealed_by_move";
