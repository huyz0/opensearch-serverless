//! Cluster blocks: what the cluster or an index refuses, globally and per
//! index.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/block/ClusterBlocks.java`
//! and `ClusterBlock.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::{Map, Set};
use crate::wire::read_list;

const WHAT: &str = "a cluster block";

/// The levels a block applies at (`ClusterBlockLevel` ordinals).
pub const LEVELS: [&str; 5] = [
    "read",
    "write",
    "metadata_read",
    "metadata_write",
    "create_index",
];

/// One block.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClusterBlock {
    /// The block's id (`5` for an index's read-only block...).
    pub id: i32,
    /// Its uuid, for blocks that carry one.
    pub uuid: Option<String>,
    /// What it is, for people.
    pub description: String,
    /// The `ClusterBlockLevel` ordinals it applies at, in wire order.
    pub levels: Vec<i32>,
    /// Whether an operation it refuses may be retried.
    pub retryable: bool,
    /// Whether the state is not persisted while it holds.
    pub disable_state_persistence: bool,
    /// The REST status name of a refusal (`FORBIDDEN`).
    pub status: String,
    /// Whether releasing resources is allowed under it.
    pub allow_release_resources: bool,
}

impl ClusterBlock {
    /// `new ClusterBlock(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; malformed for a level past the last.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let id = input.vint(WHAT)?;
        let uuid = input.optional_string(WHAT)?;
        let description = input.string(WHAT)?;
        let levels = read_list(input, 1, WHAT, |i| {
            let level = i.vint(WHAT)?;
            if usize::try_from(level).is_ok_and(|l| l < LEVELS.len()) {
                Ok(level)
            } else {
                Err(StateError::malformed(WHAT, "a level past the last"))
            }
        })?;
        Ok(Self {
            id,
            uuid,
            description,
            levels,
            retryable: input.bool(WHAT)?,
            disable_state_persistence: input.bool(WHAT)?,
            status: input.string(WHAT)?,
            allow_release_resources: input.bool(WHAT)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.vint(self.id)?;
        out.optional_string(self.uuid.as_deref())?;
        out.string(&self.description)?;
        out.count(self.levels.len())?;
        for level in &self.levels {
            out.vint(*level)?;
        }
        out.bool(self.retryable)?;
        out.bool(self.disable_state_persistence)?;
        out.string(&self.status)?;
        out.bool(self.allow_release_resources)?;
        Ok(())
    }
}

/// The global and per-index blocks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClusterBlocks {
    /// Blocks on the whole cluster.
    pub global: Set<ClusterBlock>,
    /// Blocks per index name.
    pub indices: Map<String, Set<ClusterBlock>>,
}

fn read_set(input: &mut Input<'_>) -> Result<Set<ClusterBlock>, StateError> {
    // A block is at least a vint, two booleans, a string, a count and two more booleans.
    Ok(Set::from_vec(read_list(
        input,
        8,
        WHAT,
        ClusterBlock::read,
    )?))
}

fn write_set(out: &mut Output<'_>, set: &Set<ClusterBlock>) -> Result<(), StateError> {
    out.count(set.len())?;
    for block in set.as_slice() {
        block.write(out)?;
    }
    Ok(())
}

impl ClusterBlocks {
    /// `ClusterBlocks.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let global = read_set(input)?;
        let count = input.count(2, WHAT)?;
        let mut indices = Map::new();
        for _ in 0..count {
            let name = input.string(WHAT)?;
            indices.insert(name, read_set(input)?);
        }
        Ok(Self { global, indices })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        write_set(out, &self.global)?;
        out.count(self.indices.len())?;
        for (name, set) in self.indices.iter() {
            out.string(name)?;
            write_set(out, set)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(levels: Vec<i32>) -> ClusterBlock {
        ClusterBlock {
            id: 8,
            uuid: Some("u".into()),
            description: "index write (api)".into(),
            levels,
            retryable: true,
            disable_state_persistence: false,
            status: "FORBIDDEN".into(),
            allow_release_resources: true,
        }
    }

    #[test]
    fn every_level_round_trips_and_one_past_the_last_is_refused() {
        let all = block(vec![0, 1, 2, 3, 4]);
        let mut buf = Vec::new();
        all.write(&mut Output::new(&mut buf, 256)).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(ClusterBlock::read(&mut input).unwrap(), all);
        assert_eq!(input.remaining(), 0);

        let mut buf = Vec::new();
        block(vec![5])
            .write(&mut Output::new(&mut buf, 256))
            .unwrap();
        assert!(ClusterBlock::read(&mut Input::new(&buf)).is_err());
    }
}
