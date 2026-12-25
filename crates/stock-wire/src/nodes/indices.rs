//! The indices section of a node's stats (`NodeIndicesStats`), for a node
//! holding no shard.
//!
//! Ported from `server/src/main/java/org/opensearch/indices/NodeIndicesStats.java`,
//! `action/admin/indices/stats/StatusCounterStats.java`, `DocStatusStats.java`
//! and `SearchResponseStatusStats.java`, at 3.10.0. Stats by index or by
//! shard are written as empty maps: there is no index or shard to list.

use oss_transport::stream::Output;

use crate::Error;
use crate::stats::{CommonStats, CommonStatsFlags};

/// Which breakdown the stats carry, as the request's flags chose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The request did not ask for a level (`includeIndicesStatsByLevel`
    /// unset): stock writes its stats by shard, here none.
    Unleveled,
    /// `node`, or no level named: no breakdown.
    Node,
    /// `indices`: stats by index, here none.
    Indices,
    /// `shards`: stats by shard, here none.
    Shards,
}

impl Level {
    /// The level `flags` ask for, as `NodeIndicesStats.getAcceptedLevel`
    /// picks it.
    ///
    /// # Errors
    ///
    /// A level stock does not know is refused by name, as stock refuses it.
    pub fn of(flags: &CommonStatsFlags) -> Result<Self, Error> {
        if !flags.by_level {
            return Ok(Self::Unleveled);
        }
        match flags.levels.first().map(String::as_str) {
            None | Some("node") => Ok(Self::Node),
            Some("indices") => Ok(Self::Indices),
            Some("shards") => Ok(Self::Shards),
            Some(other) => Err(Error::unsupported("a node stats level", other)),
        }
    }
}

/// Document and search response counts by HTTP status class
/// (`StatusCounterStats`): 2xx, 3xx, 4xx, 5xx and other, in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusCounters {
    /// Indexed documents by status.
    pub docs: [i64; 5],
    /// Search responses by status.
    pub search_responses: [i64; 5],
}

impl StatusCounters {
    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        for counts in [&self.docs, &self.search_responses] {
            out.bool(true)?;
            out.count(counts.len())?;
            for count in counts {
                out.long(*count)?;
            }
        }
        Ok(())
    }
}

/// `NodeIndicesStats` of a node holding no shard.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeIndicesStats {
    /// The totals.
    pub stats: CommonStats,
    /// The breakdown asked for.
    pub level: Level,
    /// The status counters.
    pub status: StatusCounters,
}

impl NodeIndicesStats {
    /// What a node holding no shard answers to `flags`: every asked
    /// section at zero.
    ///
    /// # Errors
    ///
    /// As [`Level::of`].
    pub fn empty(flags: &CommonStatsFlags) -> Result<Self, Error> {
        Ok(Self {
            stats: CommonStats::for_flags(flags),
            level: Level::of(flags)?,
            status: StatusCounters::default(),
        })
    }

    /// `NodeIndicesStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.stats.write(out)?;
        let (by_index, by_shard) = match self.level {
            Level::Unleveled | Level::Shards => (false, true),
            Level::Node => (false, false),
            Level::Indices => (true, false),
        };
        for present in [by_index, by_shard] {
            out.bool(present)?;
            if present {
                out.count(0)?;
            }
        }
        out.bool(true)?;
        self.status.write(out)
    }
}
