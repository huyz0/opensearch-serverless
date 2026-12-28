//! The sixteen sections of `CommonStats`, each as its `writeTo` writes it
//! at 3.10.0.
//!
//! Ported from `server/src/main/java/org/opensearch/index/` at 3.10.0:
//! `shard/DocsStats`, `store/StoreStats`, `shard/IndexingStats`,
//! `get/GetStats`, `search/stats/SearchStats`, `merge/MergeStats` with
//! `merge/MergedSegmentWarmerStats`, `refresh/RefreshStats`,
//! `flush/FlushStats`, `warmer/WarmerStats`, `cache/query/QueryCacheStats`,
//! `fielddata/FieldDataStats`, `engine/SegmentsStats` with
//! `remote/RemoteSegmentStats` and `ReplicationStats`,
//! `translog/TranslogStats` with `translog/RemoteTranslogStats`,
//! `cache/request/RequestCacheStats` and `recovery/RecoveryStats`; and
//! `search/suggest/completion/CompletionStats`. Per-field maps (field data
//! and completion by field, search groups, segment file sizes) are written
//! empty or absent: a node holding no shard has none.

use oss_transport::stream::Output;

use super::optional;
use crate::Error;

/// Declares a section whose fields are all counters, written in order,
/// each with the stream encoding named beside it.
macro_rules! counters {
    ($(#[$doc:meta])* $name:ident { $($(#[$fdoc:meta])* $field:ident: $enc:ident),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub struct $name {
            $($(#[$fdoc])* #[doc = concat!("The `", stringify!($field), "` counter.")] pub $field: i64,)+
        }

        impl $name {
            /// The section's `writeTo`.
            ///
            /// # Errors
            ///
            /// Past the writer's limit.
            pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
                $(counters!(@write out, $enc, self.$field);)+
                Ok(())
            }
        }
    };
    (@write $out:ident, vlong, $value:expr) => { $out.vlong($value)? };
    (@write $out:ident, long, $value:expr) => { $out.long($value)? };
    (@write $out:ident, zlong, $value:expr) => { $out.zlong($value)? };
    (@write $out:ident, vint, $value:expr) => { $out.vint(vint($value)?)? };
    (@write $out:ident, flag, $value:expr) => { $out.bool($value != 0)? };
}

/// A counter written as a `vInt`, refused when it does not fit one.
fn vint(value: i64) -> Result<i32, Error> {
    i32::try_from(value).map_err(|_| Error::malformed("a stats counter", "past an int"))
}

counters!(
    /// `DocsStats`.
    DocsStats {
        count: vlong,
        deleted: vlong,
        total_size_in_bytes: vlong
    }
);

counters!(
    /// `StoreStats`.
    StoreStats {
        size_in_bytes: vlong,
        reserved_size: zlong
    }
);

counters!(
    /// `GetStats`.
    GetStats {
        exists_count: vlong,
        exists_time_in_millis: vlong,
        missing_count: vlong,
        missing_time_in_millis: vlong,
        current: vlong,
    }
);

counters!(
    /// `RefreshStats`.
    RefreshStats {
        total: vlong,
        total_time_in_millis: vlong,
        external_total: vlong,
        external_total_time_in_millis: vlong,
        listeners: vint,
    }
);

counters!(
    /// `FlushStats`.
    FlushStats {
        total: vlong,
        total_time_in_millis: vlong,
        periodic: vlong
    }
);

counters!(
    /// `WarmerStats`.
    WarmerStats {
        current: vlong,
        total: vlong,
        total_time_in_millis: vlong
    }
);

counters!(
    /// `QueryCacheStats`.
    QueryCacheStats {
        ram_bytes_used: long,
        hit_count: long,
        miss_count: long,
        cache_count: long,
        cache_size: long,
    }
);

counters!(
    /// `RequestCacheStats`.
    RequestCacheStats {
        memory_size: vlong,
        evictions: vlong,
        hit_count: vlong,
        miss_count: vlong
    }
);

counters!(
    /// `RecoveryStats`.
    RecoveryStats {
        current_as_source: vint,
        current_as_target: vint,
        throttle_time_in_nanos: long
    }
);

counters!(
    /// `IndexingStats`: its total `Stats`, nothing else at 3.10.0.
    IndexingStats {
        index_count: vlong,
        index_time_in_millis: vlong,
        index_current: vlong,
        index_failed_count: vlong,
        delete_count: vlong,
        delete_time_in_millis: vlong,
        delete_current: vlong,
        noop_update_count: vlong,
        /// `isThrottled`, written as a boolean: any value but zero is true.
        is_throttled: flag,
        throttle_time_in_millis: long,
        max_last_index_request_timestamp: long,
    }
);

counters!(
    /// `MergedSegmentWarmerStats`, the tail of `MergeStats`.
    MergeWarmerStats {
        total_invocations_count: vlong,
        total_time_millis: vlong,
        total_failure_count: vlong,
        total_bytes_sent: vlong,
        total_bytes_received: vlong,
        total_send_time_millis: vlong,
        total_receive_time_millis: vlong,
        ongoing_count: vlong,
    }
);

counters!(
    /// `RemoteSegmentStats`, inside `SegmentsStats`.
    RemoteSegmentStats {
        upload_bytes_started: long,
        upload_bytes_failed: long,
        upload_bytes_succeeded: long,
        download_bytes_started: long,
        download_bytes_failed: long,
        download_bytes_succeeded: long,
        max_refresh_time_lag: long,
        max_refresh_bytes_lag: long,
        total_refresh_bytes_lag: long,
        total_upload_time: long,
        total_download_time: long,
        total_rejections: vlong,
    }
);

counters!(
    /// `ReplicationStats`, inside `SegmentsStats`.
    ReplicationStats {
        max_bytes_behind: vlong,
        total_bytes_behind: vlong,
        max_replication_lag: vlong
    }
);

counters!(
    /// `RemoteTranslogStats`, inside `TranslogStats`.
    RemoteTranslogStats {
        total_uploads_started: vlong,
        total_uploads_failed: vlong,
        total_uploads_succeeded: vlong,
        upload_bytes_started: vlong,
        upload_bytes_failed: vlong,
        upload_bytes_succeeded: vlong,
    }
);

counters!(
    /// One phase's counters in the search request stats (`PhaseStatsLongHolder`).
    PhaseStats {
        current: vlong,
        total: vlong,
        time_in_millis: vlong
    }
);

/// The search request phases stock reports, in the order its `HashMap`
/// iterates them at 3.10.0 (`took`, then `SearchPhaseName`'s phases).
pub const SEARCH_PHASES: [&str; 7] = [
    "took",
    "dfs_query",
    "expand",
    "dfs_pre_query",
    "can_match",
    "query",
    "fetch",
];

/// `SearchStats`: the total `Stats` and the open contexts; no groups.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchStats {
    /// `query_total`, `query_time_in_millis`, `query_current`, then the same
    /// for fetch, scroll, suggest and point in time, in that order.
    pub counts: [i64; 15],
    /// The request phases' counters, in [`SEARCH_PHASES`] order.
    pub phases: [PhaseStats; 7],
    /// `concurrent_query_total`, `_time_in_millis`, `_current`, and
    /// `concurrent_avg_slice_count`'s numerator (`queryConcurrency`).
    pub concurrent: [i64; 4],
    /// `search_idle_reactivate_count_total`.
    pub idle_reactivate_count: i64,
    /// `startree_query_total`, `_time_in_millis`, `_current`.
    pub star_tree: [i64; 3],
    /// `query_failed`.
    pub query_failed: i64,
    /// `startree_query_failed`.
    pub star_tree_failed: i64,
    /// `open_contexts`.
    pub open_contexts: i64,
}

impl SearchStats {
    /// `SearchStats.writeTo`, with its `Stats.writeTo`; a negative current
    /// count is written as zero, as stock writes it.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        for value in self.counts {
            out.vlong(value)?;
        }
        out.count(SEARCH_PHASES.len())?;
        for (name, phase) in SEARCH_PHASES.iter().zip(&self.phases) {
            out.string(name)?;
            PhaseStats {
                current: phase.current.max(0),
                ..*phase
            }
            .write(out)?;
        }
        for value in self.concurrent {
            out.vlong(value)?;
        }
        out.vlong(self.idle_reactivate_count)?;
        for value in self.star_tree {
            out.vlong(value)?;
        }
        out.vlong(self.query_failed)?;
        out.vlong(self.star_tree_failed)?;
        out.vlong(self.open_contexts)?;
        // No search groups.
        out.bool(false)?;
        Ok(())
    }
}

/// `MergeStats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeStats {
    /// `total`, `total_time_in_millis`, `total_docs`, `total_size_in_bytes`,
    /// `current`, `current_docs`, `current_size_in_bytes`,
    /// `total_stopped_time_in_millis`, `total_throttled_time_in_millis`,
    /// `total_auto_throttle_in_bytes`, in that order.
    pub counts: [i64; 10],
    /// `unreferenced_file_cleanups_performed`, when known.
    pub unreferenced_file_cleanups: Option<i64>,
    /// The merged segment warmer's counters.
    pub warmer: MergeWarmerStats,
}

impl Default for MergeStats {
    /// `new MergeStats()`: zeros, and zero cleanups rather than unknown.
    fn default() -> Self {
        Self {
            counts: [0; 10],
            unreferenced_file_cleanups: Some(0),
            warmer: MergeWarmerStats::default(),
        }
    }
}

impl MergeStats {
    /// `MergeStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        for value in self.counts {
            out.vlong(value)?;
        }
        match self.unreferenced_file_cleanups {
            None => out.bool(false)?,
            Some(value) => {
                out.bool(true)?;
                out.vlong(value)?;
            }
        }
        self.warmer.write(out)
    }
}

/// `FieldDataStats`, without the per-field breakdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldDataStats {
    /// `memory_size_in_bytes`.
    pub memory_size: i64,
    /// `evictions`.
    pub evictions: i64,
}

impl FieldDataStats {
    /// `FieldDataStats.writeTo`, no fields.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.memory_size)?;
        out.vlong(self.evictions)?;
        Ok(out.bool(false)?)
    }
}

/// `CompletionStats`, without the per-field breakdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompletionStats {
    /// `size_in_bytes`.
    pub size_in_bytes: i64,
}

impl CompletionStats {
    /// `CompletionStats.writeTo`, no fields.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.size_in_bytes)?;
        Ok(out.bool(false)?)
    }
}

/// `SegmentsStats`, with no file sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentsStats {
    /// `count`.
    pub count: i64,
    /// `index_writer_memory_in_bytes`.
    pub index_writer_memory: i64,
    /// `version_map_memory_in_bytes`.
    pub version_map_memory: i64,
    /// `fixed_bit_set_memory_in_bytes`.
    pub bitset_memory: i64,
    /// `max_unsafe_auto_id_timestamp`: `Long.MIN_VALUE` when there is none.
    pub max_unsafe_auto_id_timestamp: i64,
    /// The remote store's upload and download counters.
    pub remote: Option<RemoteSegmentStats>,
    /// Segment replication's lag.
    pub replication: Option<ReplicationStats>,
}

impl Default for SegmentsStats {
    /// `new SegmentsStats()`.
    fn default() -> Self {
        Self {
            count: 0,
            index_writer_memory: 0,
            version_map_memory: 0,
            bitset_memory: 0,
            max_unsafe_auto_id_timestamp: i64::MIN,
            remote: Some(RemoteSegmentStats::default()),
            replication: Some(ReplicationStats::default()),
        }
    }
}

impl SegmentsStats {
    /// `SegmentsStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.count)?;
        out.long(self.index_writer_memory)?;
        out.long(self.version_map_memory)?;
        out.long(self.bitset_memory)?;
        out.long(self.max_unsafe_auto_id_timestamp)?;
        // No file sizes.
        out.count(0)?;
        optional(out, self.remote.as_ref(), RemoteSegmentStats::write)?;
        optional(out, self.replication.as_ref(), ReplicationStats::write)
    }
}

/// `TranslogStats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslogStats {
    /// `operations`.
    pub operations: i64,
    /// `size_in_bytes`.
    pub size_in_bytes: i64,
    /// `uncommitted_operations`.
    pub uncommitted_operations: i64,
    /// `uncommitted_size_in_bytes`.
    pub uncommitted_size_in_bytes: i64,
    /// `earliest_last_modified_age`.
    pub earliest_last_modified_age: i64,
    /// The remote translog's upload counters.
    pub remote: Option<RemoteTranslogStats>,
}

impl Default for TranslogStats {
    /// `new TranslogStats()`.
    fn default() -> Self {
        Self {
            operations: 0,
            size_in_bytes: 0,
            uncommitted_operations: 0,
            uncommitted_size_in_bytes: 0,
            earliest_last_modified_age: 0,
            remote: Some(RemoteTranslogStats::default()),
        }
    }
}

impl TranslogStats {
    /// `TranslogStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit, or an operation count past an int.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(vint(self.operations)?)?;
        out.vlong(self.size_in_bytes)?;
        out.vint(vint(self.uncommitted_operations)?)?;
        out.vlong(self.uncommitted_size_in_bytes)?;
        out.vlong(self.earliest_last_modified_age)?;
        optional(out, self.remote.as_ref(), RemoteTranslogStats::write)
    }
}
