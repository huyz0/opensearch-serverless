//! `CommonStatsFlags`: which sections of the indices stats are asked for,
//! and at what level.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/stats/CommonStatsFlags.java`
//! at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::common::write_strings;

const WHAT: &str = "common stats flags";

/// A section of `CommonStats`, by the bit stock gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    /// `store`, bit 0.
    Store = 0,
    /// `indexing`, bit 1.
    Indexing = 1,
    /// `get`, bit 2.
    Get = 2,
    /// `search`, bit 3.
    Search = 3,
    /// `merge`, bit 4.
    Merge = 4,
    /// `flush`, bit 5.
    Flush = 5,
    /// `refresh`, bit 6.
    Refresh = 6,
    /// `query_cache`, bit 7.
    QueryCache = 7,
    /// `fielddata`, bit 8.
    FieldData = 8,
    /// `docs`, bit 9.
    Docs = 9,
    /// `warmer`, bit 10.
    Warmer = 10,
    /// `completion`, bit 11.
    Completion = 11,
    /// `segments`, bit 12.
    Segments = 12,
    /// `translog`, bit 13.
    Translog = 13,
    /// `request_cache`, bit 15 (bit 14 was `suggest`, long gone).
    RequestCache = 15,
    /// `recovery`, bit 16.
    Recovery = 16,
}

impl Flag {
    /// Every flag, in stock's declaration order.
    pub const ALL: [Self; 16] = [
        Self::Store,
        Self::Indexing,
        Self::Get,
        Self::Search,
        Self::Merge,
        Self::Flush,
        Self::Refresh,
        Self::QueryCache,
        Self::FieldData,
        Self::Docs,
        Self::Warmer,
        Self::Completion,
        Self::Segments,
        Self::Translog,
        Self::RequestCache,
        Self::Recovery,
    ];

    const fn bit(self) -> i64 {
        1 << (self as u32)
    }
}

/// `CommonStatsFlags` as the stream carries it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommonStatsFlags {
    /// The asked sections, one bit each ([`Flag`]). Bits no flag names
    /// are ignored, as Java's reader ignores them.
    pub bits: i64,
    /// Search groups to report apart.
    pub groups: Vec<String>,
    /// Field data fields to report apart.
    pub field_data_fields: Vec<String>,
    /// Completion fields to report apart.
    pub completion_fields: Vec<String>,
    /// `includeSegmentFileSizes`.
    pub segment_file_sizes: bool,
    /// `includeUnloadedSegments`.
    pub unloaded_segments: bool,
    /// `includeAllShardIndexingPressureTrackers`.
    pub all_pressure_trackers: bool,
    /// `includeOnlyTopIndexingPressureMetrics`.
    pub top_pressure_metrics: bool,
    /// `includeCaches`: `CacheType` ordinals (0 is the request cache, the
    /// only one 3.10.0 has).
    pub caches: Vec<u8>,
    /// The levels asked for (`node`, `indices`, `shards`); the first
    /// counts.
    pub levels: Vec<String>,
    /// `includeIndicesStatsByLevel`: whether the level is honoured.
    pub by_level: bool,
}

impl CommonStatsFlags {
    /// Whether `flag`'s section is asked for.
    pub const fn has(&self, flag: Flag) -> bool {
        self.bits & flag.bit() != 0
    }

    /// The flags with every section asked for and nothing else.
    pub fn all() -> Self {
        Self {
            bits: Flag::ALL.iter().fold(0, |bits, flag| bits | flag.bit()),
            ..Self::default()
        }
    }

    /// `new CommonStatsFlags(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; a cache type past the request cache is
    /// refused by its ordinal.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let bits = input.long(WHAT)?;
        let groups = input.string_array(WHAT)?;
        let field_data_fields = input.string_array(WHAT)?;
        let completion_fields = input.string_array(WHAT)?;
        let segment_file_sizes = input.bool(WHAT)?;
        let unloaded_segments = input.bool(WHAT)?;
        let all_pressure_trackers = input.bool(WHAT)?;
        let top_pressure_metrics = input.bool(WHAT)?;
        let count = input.count(1, WHAT)?;
        let mut caches = crate::common::preallocated(count);
        for _ in 0..count {
            let ordinal = input.vint("a cache type")?;
            if ordinal != 0 {
                return Err(Error::unsupported("a cache type", ordinal.to_string()));
            }
            // ALLOC: one byte an entry, bounded by the bytes left.
            caches.push(0);
        }
        let levels = input.string_array(WHAT)?;
        let by_level = input.bool(WHAT)?;
        Ok(Self {
            bits,
            groups,
            field_data_fields,
            completion_fields,
            segment_file_sizes,
            unloaded_segments,
            all_pressure_trackers,
            top_pressure_metrics,
            caches,
            levels,
            by_level,
        })
    }

    /// `CommonStatsFlags.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.long(self.bits)?;
        write_strings(out, &self.groups)?;
        write_strings(out, &self.field_data_fields)?;
        write_strings(out, &self.completion_fields)?;
        out.bool(self.segment_file_sizes)?;
        out.bool(self.unloaded_segments)?;
        out.bool(self.all_pressure_trackers)?;
        out.bool(self.top_pressure_metrics)?;
        out.count(self.caches.len())?;
        for cache in &self.caches {
            out.vint(i32::from(*cache))?;
        }
        write_strings(out, &self.levels)?;
        out.bool(self.by_level)?;
        Ok(())
    }
}
