//! An index's unit layout, from its descriptor: the live units a search
//! of an index with a shard mode visits.

use std::sync::Arc;

use crate::error::ReaderError;

/// The unit layout a descriptor holds.
pub(crate) fn layout_of(
    bytes: &[u8],
) -> Result<Arc<oss_cluster::routing::UnitLayout>, ReaderError> {
    let record = oss_format::UnitLayoutRecord::parse(bytes)?;
    oss_cluster::routing::UnitLayout::from_record(&record)
        .map(Arc::new)
        .map_err(|_| {
            ReaderError::Format(oss_format::FormatError::Corrupt {
                what: "unit layout",
                reason: "the units do not cover the hash space",
            })
        })
}

impl crate::shard_files::IndexMeta {
    /// The shards a fan-out visits, ascending: the live units of an index
    /// with a shard mode, never a retired or pending one, else
    /// `0..number_of_shards`.
    pub fn live_shards(&self) -> Vec<u32> {
        match &self.layout {
            Some(layout) => {
                oss_cluster::routing::IndexRouting::Units(Arc::clone(layout)).live_shards()
            }
            None => oss_cluster::routing::IndexRouting::live_of(self.number_of_shards, None),
        }
    }
}
