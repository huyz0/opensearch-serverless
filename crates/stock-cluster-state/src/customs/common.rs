//! Wire pieces several customs share: indices, shard ids, snapshot ids,
//! lists and string-keyed maps.
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/index/Index.java`,
//! `core/index/shard/ShardId.java`, `server/src/main/java/org/opensearch/snapshots/SnapshotId.java`,
//! `snapshots/Snapshot.java`, and `StreamInput.readList` / `readMap` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Map;
use crate::wire::vec_for;

/// An index (`Index`): its name and uuid.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Index {
    /// The name.
    pub name: String,
    /// The uuid.
    pub uuid: String,
}

impl Index {
    /// Reads one.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string("an index's name")?,
            uuid: input.string("an index's uuid")?,
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        Ok(out.string(&self.uuid)?)
    }
}

/// A shard (`ShardId`): its index and number.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShardId {
    /// The index.
    pub index: Index,
    /// The shard number.
    pub id: i32,
}

impl ShardId {
    /// Reads one.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            index: Index::read(input)?,
            id: input.vint("a shard id")?,
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        self.index.write(out)?;
        Ok(out.vint(self.id)?)
    }
}

/// A snapshot's name and uuid (`SnapshotId`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SnapshotId {
    /// The name.
    pub name: String,
    /// The uuid.
    pub uuid: String,
}

impl SnapshotId {
    /// Reads one.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string("a snapshot's name")?,
            uuid: input.string("a snapshot's uuid")?,
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        Ok(out.string(&self.uuid)?)
    }
}

/// A snapshot in a repository (`Snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Snapshot {
    /// The repository's name.
    pub repository: String,
    /// The snapshot.
    pub id: SnapshotId,
}

impl Snapshot {
    /// Reads one.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            repository: input.string("a snapshot's repository")?,
            id: SnapshotId::read(input)?,
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.repository)?;
        self.id.write(out)
    }
}

/// `readList`: a count, then each item. Each item takes at least `min_each`
/// bytes, which bounds the count by the bytes left.
///
/// # Errors
///
/// As the stream reads and as `read`.
pub fn read_list<'a, T>(
    input: &mut Input<'a>,
    min_each: usize,
    what: &'static str,
    mut read: impl FnMut(&mut Input<'a>) -> Result<T, StateError>,
) -> Result<Vec<T>, StateError> {
    let count = input.count(min_each, what)?;
    let mut items = vec_for(count);
    for _ in 0..count {
        items.push(read(input)?);
    }
    Ok(items)
}

/// `writeList` / `writeCollection`: a count, then each item.
///
/// # Errors
///
/// As the stream writes and as `write`.
pub fn write_list<T>(
    out: &mut Output<'_>,
    items: &[T],
    mut write: impl FnMut(&mut Output<'_>, &T) -> Result<(), StateError>,
) -> Result<(), StateError> {
    out.count(items.len())?;
    items.iter().try_for_each(|item| write(out, item))
}

/// Adds a key read off the wire, refusing one already read: a Java map has
/// each key once, and a repeat would not write back.
///
/// # Errors
///
/// Malformed for a repeated key.
pub fn insert_unique<V>(
    map: &mut Map<String, V>,
    key: String,
    value: V,
    what: &'static str,
) -> Result<(), StateError> {
    if map.get(&key).is_some() {
        return Err(StateError::malformed(what, "a key appears twice"));
    }
    map.insert(key, value);
    Ok(())
}

/// `readMap(readString, read)`: a count, then each key and value.
///
/// # Errors
///
/// As the stream reads and as `read`; malformed for a repeated key.
pub fn read_string_map<'a, V>(
    input: &mut Input<'a>,
    min_value: usize,
    what: &'static str,
    mut read: impl FnMut(&mut Input<'a>) -> Result<V, StateError>,
) -> Result<Map<String, V>, StateError> {
    // A key is at least its length byte.
    let count = input.count(min_value.saturating_add(1), what)?;
    let mut map = Map::new();
    for _ in 0..count {
        let key = input.string(what)?;
        let value = read(input)?;
        insert_unique(&mut map, key, value, what)?;
    }
    Ok(map)
}

/// `writeMap(writeString, write)`, in the order read.
///
/// # Errors
///
/// As the stream writes and as `write`.
pub fn write_string_map<V>(
    out: &mut Output<'_>,
    map: &Map<String, V>,
    mut write: impl FnMut(&mut Output<'_>, &V) -> Result<(), StateError>,
) -> Result<(), StateError> {
    out.count(map.len())?;
    for (key, value) in map.iter() {
        out.string(key)?;
        write(out, value)?;
    }
    Ok(())
}

/// A byte read as one of `0..=max`, as Java's `fromValue` enums refuse any
/// other.
///
/// # Errors
///
/// As the stream reads; malformed for a byte past `max`.
pub fn read_state_byte(
    input: &mut Input<'_>,
    max: u8,
    what: &'static str,
) -> Result<u8, StateError> {
    let value = input.byte(what)?;
    if value > max {
        return Err(StateError::malformed(what, "no state has this value"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeated_key_and_a_state_past_its_range_are_refused() {
        let mut map = Map::new();
        insert_unique(&mut map, "k".to_owned(), 1, "a map").unwrap();
        assert!(insert_unique(&mut map, "k".to_owned(), 2, "a map").is_err());
        assert_eq!(map.get("k"), Some(&1));
        assert!(read_state_byte(&mut Input::new(&[4]), 3, "a state").is_err());
        assert_eq!(
            read_state_byte(&mut Input::new(&[3]), 3, "a state").unwrap(),
            3
        );
    }
}
