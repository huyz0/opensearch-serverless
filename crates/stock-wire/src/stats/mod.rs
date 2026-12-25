//! Indices statistics as stock writes them: `CommonStats`, its sixteen
//! sections and the flags that choose them (`CommonStatsFlags`).
//!
//! A node's stats and, later, the indices stats broadcast both carry these.
//! The sections are written, never read: this node only answers with them.
//! A section is a set of counters a node holding no shard reports as zero,
//! so [`CommonStats::for_flags`] builds what Java's `new CommonStats(flags)`
//! does.

mod flags;
mod sections;

pub use flags::{CommonStatsFlags, Flag};
pub use sections::{
    CompletionStats, DocsStats, FieldDataStats, FlushStats, GetStats, IndexingStats, MergeStats,
    MergeWarmerStats, PhaseStats, QueryCacheStats, RecoveryStats, RefreshStats, RemoteSegmentStats,
    RemoteTranslogStats, ReplicationStats, RequestCacheStats, SEARCH_PHASES, SearchStats,
    SegmentsStats, StoreStats, TranslogStats, WarmerStats,
};

use oss_transport::stream::Output;

use crate::Error;

/// `CommonStats`: each section present only when its flag was asked for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CommonStats {
    /// `docs`.
    pub docs: Option<DocsStats>,
    /// `store`.
    pub store: Option<StoreStats>,
    /// `indexing`.
    pub indexing: Option<IndexingStats>,
    /// `get`.
    pub get: Option<GetStats>,
    /// `search`.
    pub search: Option<SearchStats>,
    /// `merges`.
    pub merge: Option<MergeStats>,
    /// `refresh`.
    pub refresh: Option<RefreshStats>,
    /// `flush`.
    pub flush: Option<FlushStats>,
    /// `warmer`.
    pub warmer: Option<WarmerStats>,
    /// `query_cache`.
    pub query_cache: Option<QueryCacheStats>,
    /// `fielddata`.
    pub field_data: Option<FieldDataStats>,
    /// `completion`.
    pub completion: Option<CompletionStats>,
    /// `segments`.
    pub segments: Option<SegmentsStats>,
    /// `translog`.
    pub translog: Option<TranslogStats>,
    /// `request_cache`.
    pub request_cache: Option<RequestCacheStats>,
    /// `recovery`.
    pub recovery: Option<RecoveryStats>,
}

impl CommonStats {
    /// `new CommonStats(flags)`: every asked section, at zero.
    pub fn for_flags(flags: &CommonStatsFlags) -> Self {
        let on = |flag| flags.has(flag);
        Self {
            docs: on(Flag::Docs).then(DocsStats::default),
            store: on(Flag::Store).then(StoreStats::default),
            indexing: on(Flag::Indexing).then(IndexingStats::default),
            get: on(Flag::Get).then(GetStats::default),
            search: on(Flag::Search).then(SearchStats::default),
            merge: on(Flag::Merge).then(MergeStats::default),
            refresh: on(Flag::Refresh).then(RefreshStats::default),
            flush: on(Flag::Flush).then(FlushStats::default),
            warmer: on(Flag::Warmer).then(WarmerStats::default),
            query_cache: on(Flag::QueryCache).then(QueryCacheStats::default),
            field_data: on(Flag::FieldData).then(FieldDataStats::default),
            completion: on(Flag::Completion).then(CompletionStats::default),
            segments: on(Flag::Segments).then(SegmentsStats::default),
            translog: on(Flag::Translog).then(TranslogStats::default),
            request_cache: on(Flag::RequestCache).then(RequestCacheStats::default),
            recovery: on(Flag::Recovery).then(RecoveryStats::default),
        }
    }

    /// `CommonStats.writeTo`: each section as an optional writeable, in
    /// stock's order.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        optional(out, self.docs.as_ref(), DocsStats::write)?;
        optional(out, self.store.as_ref(), StoreStats::write)?;
        optional(out, self.indexing.as_ref(), IndexingStats::write)?;
        optional(out, self.get.as_ref(), GetStats::write)?;
        optional(out, self.search.as_ref(), SearchStats::write)?;
        optional(out, self.merge.as_ref(), MergeStats::write)?;
        optional(out, self.refresh.as_ref(), RefreshStats::write)?;
        optional(out, self.flush.as_ref(), FlushStats::write)?;
        optional(out, self.warmer.as_ref(), WarmerStats::write)?;
        optional(out, self.query_cache.as_ref(), QueryCacheStats::write)?;
        optional(out, self.field_data.as_ref(), FieldDataStats::write)?;
        optional(out, self.completion.as_ref(), CompletionStats::write)?;
        optional(out, self.segments.as_ref(), SegmentsStats::write)?;
        optional(out, self.translog.as_ref(), TranslogStats::write)?;
        optional(out, self.request_cache.as_ref(), RequestCacheStats::write)?;
        optional(out, self.recovery.as_ref(), RecoveryStats::write)
    }
}

/// `writeOptionalWriteable`: a flag, then the value when there is one.
///
/// # Errors
///
/// Past the writer's limit.
pub fn optional<T>(
    out: &mut Output<'_>,
    value: Option<&T>,
    write: impl FnOnce(&T, &mut Output<'_>) -> Result<(), Error>,
) -> Result<(), Error> {
    match value {
        None => Ok(out.bool(false)?),
        Some(value) => {
            out.bool(true)?;
            write(value, out)
        }
    }
}
