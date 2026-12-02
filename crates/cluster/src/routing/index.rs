//! One index's routing, owned: built once from what its descriptor holds and
//! shared by every path that turns an id into a shard or fans out over the
//! index's shards (the Java's `DocumentRouting` with `IndexDescriptor.unitIds`).

use std::collections::BTreeSet;
use std::sync::Arc;

use super::RoutingError;
use super::document::DocumentRouting;
use super::layout::UnitLayout;

/// How one index routes, from its descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexRouting {
    /// No shard mode: core's function over `0..shards`.
    Legacy {
        /// `number_of_shards`.
        shards: u32,
        /// `index.routing_partition_size`, 1 when unset.
        partition_size: u32,
        /// `index.number_of_routing_shards`, the shard count when unset.
        routing_shards: u32,
    },
    /// A shard mode: the unit layout; the shards are its live unit ids.
    Units(Arc<UnitLayout>),
}

impl IndexRouting {
    /// The routing of an index whose descriptor says `shards`,
    /// `partition_size` and `routing_shards`, with `layout` its `unit_layout`
    /// bytes when it has one.
    ///
    /// # Errors
    ///
    /// [`RoutingError`] when the layout does not read, or a legacy index's
    /// counts are ones core refuses.
    pub fn new(
        shards: u32,
        partition_size: u32,
        routing_shards: u32,
        layout: Option<&[u8]>,
    ) -> Result<Self, RoutingError> {
        if let Some(bytes) = layout {
            return Ok(Self::Units(Arc::new(UnitLayout::parse(bytes)?)));
        }
        DocumentRouting::legacy_scaled(shards, partition_size, routing_shards)?;
        Ok(Self::Legacy {
            shards,
            partition_size,
            routing_shards,
        })
    }

    /// The routing of an index with `layout`.
    pub fn units(layout: UnitLayout) -> Self {
        Self::Units(Arc::new(layout))
    }

    /// The borrowed routing the document functions take.
    pub fn document(&self) -> DocumentRouting<'_> {
        match self {
            Self::Legacy {
                shards,
                partition_size,
                routing_shards,
            } => DocumentRouting::Legacy {
                shards: *shards,
                partition_size: *partition_size,
                routing_shards: *routing_shards,
            },
            Self::Units(layout) => DocumentRouting::Units(layout),
        }
    }

    /// The layout, for an index with a shard mode.
    pub fn layout(&self) -> Option<&UnitLayout> {
        match self {
            Self::Units(layout) => Some(layout),
            Self::Legacy { .. } => None,
        }
    }

    /// The shard a document goes to: see [`DocumentRouting::shard_for`].
    ///
    /// # Errors
    ///
    /// As [`DocumentRouting::shard_for`].
    pub fn shard_for(&self, id: &str, routing: Option<&str>) -> Result<u32, RoutingError> {
        self.document().shard_for(id, routing)
    }

    /// The shards a routed search visits: see
    /// [`DocumentRouting::shards_for_search`].
    pub fn shards_for_search(&self, routings: &[&str]) -> Option<BTreeSet<u32>> {
        self.document().shards_for_search(routings)
    }

    /// The shards a fan-out visits, ascending: the live unit ids of a moded
    /// index (never a retired or pending one), `0..shards` otherwise.
    pub fn live_shards(&self) -> Vec<u32> {
        match self {
            // ALLOC: one id per shard, bounded by the descriptor's 4,096.
            Self::Legacy { shards, .. } => (0..*shards).collect(),
            Self::Units(layout) => {
                // ALLOC: one id per live unit, bounded by the layout's 4,096.
                let mut ids: Vec<u32> = layout.units().iter().map(|u| u.id).collect();
                ids.sort_unstable();
                ids
            }
        }
    }

    /// The live shards of an index whose descriptor says `number_of_shards`
    /// and holds `layout` when it has one: [`Self::live_shards`] without the
    /// legacy counts, which a fan-out does not need. A layout that does not
    /// read lists no shard, so nothing is visited by guess.
    pub fn live_of(number_of_shards: u32, layout: Option<&[u8]>) -> Vec<u32> {
        match layout {
            Some(bytes) => UnitLayout::parse(bytes)
                .map(|l| Self::units(l).live_shards())
                .unwrap_or_default(),
            // ALLOC: one id per shard, bounded by the descriptor's 4,096.
            None => (0..number_of_shards).collect(),
        }
    }

    /// How many shards a fan-out visits.
    pub fn live_count(&self) -> usize {
        match self {
            Self::Legacy { shards, .. } => usize::try_from(*shards).unwrap_or(usize::MAX),
            Self::Units(layout) => layout.unit_count(),
        }
    }

    /// The shard ids a shard may have: `number_of_shards`, or the layout's
    /// slots, which include retired and pending units.
    pub fn slots(&self) -> u32 {
        match self {
            Self::Legacy { shards, .. } => *shards,
            Self::Units(layout) => layout.next_unit_id(),
        }
    }
}
