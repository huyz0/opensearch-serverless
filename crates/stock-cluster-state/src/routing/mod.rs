//! The routing table: which node holds each shard copy, in full and diff
//! form.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/RoutingTable.java`,
//! `IndexRoutingTable.java` and `IndexShardRoutingTable.java` at 3.10.0.
//! An index's routing changes by complete diff.

pub mod recovery;
pub mod shard;

use std::sync::Arc;

use oss_transport::stream::{Input, Output};

use crate::diff::{CompleteDiff, CompleteMapCodec, MapDiff};
use crate::error::StateError;
use crate::map::Map;
use crate::wire::read_list;

use self::shard::ShardRouting;

const WHAT: &str = "a routing table";

/// An index name and uuid (`Index`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Index {
    /// The name.
    pub name: String,
    /// The uuid.
    pub uuid: String,
}

/// One shard's copies (`IndexShardRoutingTable`).
#[derive(Debug, Clone)]
pub struct IndexShardRoutingTable {
    /// The shard number.
    pub shard_id: i32,
    /// Its copies, in wire order.
    pub shards: Vec<ShardRouting>,
}

impl PartialEq for IndexShardRoutingTable {
    /// As Java's: the same shard and the same copies, in any order.
    fn eq(&self, other: &Self) -> bool {
        self.shard_id == other.shard_id
            && self.shards.len() == other.shards.len()
            && self.shards.iter().all(|s| other.shards.contains(s))
            && other.shards.iter().all(|s| self.shards.contains(s))
    }
}

/// One index's routing (`IndexRoutingTable`).
#[derive(Debug, Clone, PartialEq)]
pub struct IndexRoutingTable {
    /// The index.
    pub index: Index,
    /// Its shards by number.
    pub shards: Map<i32, IndexShardRoutingTable>,
}

impl IndexRoutingTable {
    /// `IndexRoutingTable.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let index = Index {
            name: input.string(WHAT)?,
            uuid: input.string(WHAT)?,
        };
        let count = input.count(2, WHAT)?;
        let mut shards = Map::new();
        for _ in 0..count {
            let shard_id = input.vint(WHAT)?;
            // A copy is at least two absent strings, two booleans, a state and two absences.
            let copies = read_list(input, 7, WHAT, ShardRouting::read)?;
            shards.insert(
                shard_id,
                IndexShardRoutingTable {
                    shard_id,
                    shards: copies,
                },
            );
        }
        Ok(Self { index, shards })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.index.name)?;
        out.string(&self.index.uuid)?;
        out.count(self.shards.len())?;
        for (_, shard) in self.shards.iter() {
            out.vint(shard.shard_id)?;
            out.count(shard.shards.len())?;
            for copy in &shard.shards {
                copy.write(out)?;
            }
        }
        Ok(())
    }
}

const INDICES: CompleteMapCodec<Arc<IndexRoutingTable>> = CompleteMapCodec {
    read: |input| IndexRoutingTable::read(input).map(Arc::new),
    write: |table, out| table.write(out),
};

/// `RoutingTable`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoutingTable {
    /// The routing table's version.
    pub version: i64,
    /// Each index's routing, by name.
    pub indices: Map<String, Arc<IndexRoutingTable>>,
}

impl RoutingTable {
    /// `RoutingTable.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let version = input.long(WHAT)?;
        let count = input.count(3, WHAT)?;
        let mut indices = Map::new();
        for _ in 0..count {
            let table = IndexRoutingTable::read(input)?;
            indices.insert(table.index.name.clone(), Arc::new(table));
        }
        Ok(Self { version, indices })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.long(self.version)?;
        out.count(self.indices.len())?;
        for (_, table) in self.indices.iter() {
            table.write(out)?;
        }
        Ok(())
    }
}

/// `RoutingTableDiff`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutingTableDiff {
    /// The version after.
    pub version: i64,
    /// Index routing changes.
    pub indices: MapDiff<String, Arc<IndexRoutingTable>, CompleteDiff<Arc<IndexRoutingTable>>>,
}

impl RoutingTableDiff {
    /// `new RoutingTableDiff(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            version: input.long(WHAT)?,
            indices: MapDiff::read(input, &INDICES)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.long(self.version)?;
        self.indices.write(out, &INDICES)
    }

    /// The routing table after.
    ///
    /// # Errors
    ///
    /// [`StateError::DiffMismatch`] when a part does not apply.
    pub fn apply(&self, before: &RoutingTable) -> Result<RoutingTable, StateError> {
        Ok(RoutingTable {
            version: self.version,
            indices: self.indices.apply(&before.indices, &INDICES)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::shard::{ShardRouting, state};
    use super::*;

    fn copy(node: &str, primary: bool) -> ShardRouting {
        ShardRouting {
            current_node_id: Some(node.into()),
            relocating_node_id: None,
            primary,
            search_only: false,
            state: state::STARTED,
            recovery_source: None,
            unassigned_info: None,
            allocation_id: None,
            expected_shard_size: None,
        }
    }

    fn table(shard_id: i32, shards: Vec<ShardRouting>) -> IndexShardRoutingTable {
        IndexShardRoutingTable { shard_id, shards }
    }

    #[test]
    fn shard_tables_compare_their_copies_in_any_order() {
        let (a, b, c) = (copy("a", true), copy("b", false), copy("c", false));
        let ab = table(0, vec![a.clone(), b.clone()]);
        assert_eq!(ab, table(0, vec![b.clone(), a.clone()]));
        assert_ne!(ab, table(1, vec![a.clone(), b.clone()]));
        assert_ne!(ab, table(0, vec![a.clone()]));
        assert_ne!(ab, table(0, vec![a.clone(), c.clone()]));
        assert_ne!(table(0, vec![a.clone(), a.clone()]), table(0, vec![a, b]));
    }
}
