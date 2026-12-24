//! The smaller values an index's metadata carries: mappings, rollover
//! infos, custom data, the index context, and the split-shards record.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/MappingMetadata.java`,
//! `DiffableStringMap.java`, `Context.java`, `SplitShardsMetadata.java`,
//! `ShardRange.java` and `action/admin/indices/rollover/RolloverInfo.java`
//! (with `MaxAgeCondition`, `MaxDocsCondition`, `MaxSizeCondition`) at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::{Map, Set};
use crate::metadata::alias::CompressedXContent;
use crate::wire::generic::{GenericValue, read_map};
use crate::wire::{read_list, write_list, write_strings};

const WHAT: &str = "index metadata";

/// `MappingMetadata`: one mapping, by type (`_doc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingMetadata {
    /// The mapping type.
    pub type_name: String,
    /// The mapping source, compressed.
    pub source: CompressedXContent,
    /// Whether `_routing` is required.
    pub routing_required: bool,
}

impl MappingMetadata {
    /// `new MappingMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            type_name: input.string(WHAT)?,
            source: CompressedXContent::read(input)?,
            routing_required: input.bool(WHAT)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.type_name)?;
        self.source.write(out)?;
        Ok(out.bool(self.routing_required)?)
    }
}

/// A rollover condition that was met (`Condition`, a named writeable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// `max_age`, in millis.
    MaxAge(i64),
    /// `max_docs`.
    MaxDocs(i64),
    /// `max_size`, in bytes.
    MaxSize(i64),
}

impl Condition {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let name = input.string(WHAT)?;
        Ok(match name.as_str() {
            "max_age" => Self::MaxAge(input.long(WHAT)?),
            "max_docs" => Self::MaxDocs(input.long(WHAT)?),
            "max_size" => Self::MaxSize(input.vlong(WHAT)?),
            _ => return Err(StateError::unsupported("a rollover condition", name)),
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        match self {
            Self::MaxAge(v) => {
                out.string("max_age")?;
                out.long(*v)?;
            }
            Self::MaxDocs(v) => {
                out.string("max_docs")?;
                out.long(*v)?;
            }
            Self::MaxSize(v) => {
                out.string("max_size")?;
                out.vlong(*v)?;
            }
        }
        Ok(())
    }
}

/// `RolloverInfo`: when an alias rolled over from this index, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloverInfo {
    /// The alias rolled over.
    pub alias: String,
    /// When, epoch millis.
    pub time: i64,
    /// The conditions met.
    pub conditions: Vec<Condition>,
}

impl RolloverInfo {
    /// `new RolloverInfo(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; unsupported for a condition other than the three
    /// the server registers.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            alias: input.string(WHAT)?,
            time: input.vlong(WHAT)?,
            conditions: read_list(input, 2, WHAT, Condition::read)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.alias)?;
        out.vlong(self.time)?;
        write_list(out, &self.conditions, |o, c| c.write(o))
    }
}

/// `DiffableStringMap`: a string-to-string map written as a generic map,
/// kept as read so its tag writes back. Equality is the map's, without
/// order or tag, as Java's.
#[derive(Debug, Clone)]
pub struct StringMap(pub GenericValue);

impl PartialEq for StringMap {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.entries(), other.entries());
        a.len() == b.len() && a.iter().all(|e| b.contains(e))
    }
}

impl StringMap {
    /// `DiffableStringMap.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads; malformed when the map holds a value that is
    /// not a string.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let value = read_map(input)?;
        match &value {
            GenericValue::Map { entries, .. } => {
                if entries.iter().any(|(_, v)| v.as_str().is_none()) {
                    return Err(StateError::malformed(
                        WHAT,
                        "a string map holds a non-string",
                    ));
                }
            }
            _ => return Err(StateError::malformed(WHAT, "a string map is null")),
        }
        Ok(Self(value))
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        self.0.write(out)
    }

    /// The entries, in wire order.
    pub fn entries(&self) -> &[(String, GenericValue)] {
        match &self.0 {
            GenericValue::Map { entries, .. } => entries,
            _ => &[],
        }
    }
}

/// `DiffableStringMap.DiffableStringMapDiff`: keys removed, keys set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringMapDiff {
    /// Keys removed.
    pub deletes: Vec<String>,
    /// Keys added or changed, in wire order.
    pub upserts: Vec<(String, String)>,
}

impl StringMapDiff {
    /// Reads it.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            deletes: input.string_array(WHAT)?,
            upserts: input.string_map(WHAT)?,
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        write_strings(out, &self.deletes)?;
        Ok(out.string_map(&self.upserts)?)
    }

    /// The map after: Java copies into a `HashMap`, so the result writes
    /// as a hash map (tag 10).
    pub fn apply(&self, before: &StringMap) -> StringMap {
        let mut map: Map<String, GenericValue> = before.entries().iter().cloned().collect();
        for key in &self.deletes {
            map.remove(key.as_str());
        }
        for (key, value) in &self.upserts {
            map.insert(key.clone(), GenericValue::String(value.clone()));
        }
        StringMap(GenericValue::Map {
            tag: 10,
            entries: map.iter().cloned().collect(),
        })
    }
}

/// `Context`: an index's context (name, version, params).
#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    /// The context's name.
    pub name: String,
    /// Its version.
    pub version: Option<String>,
    /// Its params, a generic map (or null).
    pub params: GenericValue,
}

impl Context {
    /// `new Context(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string(WHAT)?,
            version: input.optional_string(WHAT)?,
            params: read_map(input)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.optional_string(self.version.as_deref())?;
        self.params.write(out)
    }
}

/// `ShardRange`: a child shard and the hash range it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShardRange {
    /// The shard id.
    pub shard_id: i32,
    /// First hash, inclusive.
    pub start: i32,
    /// Last hash, inclusive.
    pub end: i32,
}

impl ShardRange {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            shard_id: input.vint(WHAT)?,
            start: input.int(WHAT)?,
            end: input.int(WHAT)?,
        })
    }

    fn write(out: &mut Output<'_>, range: &Self) -> Result<(), StateError> {
        out.vint(range.shard_id)?;
        out.int(range.start)?;
        Ok(out.int(range.end)?)
    }
}

/// `SplitShardsMetadata`: which shards were split into which.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SplitShardsMetadata {
    /// Per root shard, its children when it was split.
    pub root_children: Vec<Option<Vec<ShardRange>>>,
    /// The highest shard id given out.
    pub max_shard_id: i32,
    /// Shards being split now.
    pub in_progress: Set<i32>,
    /// The shards that serve.
    pub active: Set<i32>,
    /// Per parent shard being split, its children.
    pub parent_to_children: Map<i32, Vec<ShardRange>>,
}

fn read_ranges(input: &mut Input<'_>) -> Result<Vec<ShardRange>, StateError> {
    read_list(input, 9, WHAT, ShardRange::read)
}

fn write_ints(out: &mut Output<'_>, set: &Set<i32>) -> Result<(), StateError> {
    write_list(out, set.as_slice(), |o, v| Ok(o.int(*v)?))
}

impl SplitShardsMetadata {
    /// `new SplitShardsMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let root_children = read_list(input, 1, WHAT, |i| {
            if i.bool(WHAT)? {
                Ok(Some(read_ranges(i)?))
            } else {
                Ok(None)
            }
        })?;
        let max_shard_id = input.vint(WHAT)?;
        let in_progress = Set::from_vec(read_list(input, 4, WHAT, |i| Ok(i.int(WHAT)?))?);
        let active = Set::from_vec(read_list(input, 4, WHAT, |i| Ok(i.int(WHAT)?))?);
        let count = input.count(5, WHAT)?;
        let mut parent_to_children = Map::new();
        for _ in 0..count {
            let parent = input.int(WHAT)?;
            parent_to_children.insert(parent, read_ranges(input)?);
        }
        Ok(Self {
            root_children,
            max_shard_id,
            in_progress,
            active,
            parent_to_children,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        write_list(out, &self.root_children, |o, children| match children {
            None => Ok(o.bool(false)?),
            Some(ranges) => {
                o.bool(true)?;
                write_list(o, ranges, ShardRange::write)
            }
        })?;
        out.vint(self.max_shard_id)?;
        write_ints(out, &self.in_progress)?;
        write_ints(out, &self.active)?;
        out.count(self.parent_to_children.len())?;
        for (parent, ranges) in self.parent_to_children.iter() {
            out.int(*parent)?;
            write_list(out, ranges, ShardRange::write)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
