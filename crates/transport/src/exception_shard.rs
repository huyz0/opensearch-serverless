//! The shard or index an OpenSearch exception is set on
//! (`OpenSearchException.setShard`, `setIndex`), carried in its metadata map
//! as `opensearch.index`, `opensearch.shard` and `opensearch.index_uuid`. A
//! Java coordinator's REST answer shows them as the error's `index`, `shard`
//! and `index_uuid`. The `opensearch.resource.*` keys are read past, not
//! kept.

use crate::error::WireError;
use crate::stream::{Input, Output};

const INDEX: &str = "opensearch.index";
const SHARD: &str = "opensearch.shard";
const UUID: &str = "opensearch.index_uuid";
const WHAT: &str = "an exception's metadata";

/// The shard an exception names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionShard {
    /// The index's name.
    pub index: String,
    /// The index's uuid.
    pub uuid: String,
    /// The shard's number.
    pub shard: i32,
}

/// The index an exception names when it names no shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionIndex {
    /// The index's name.
    pub name: String,
    /// The index's uuid, [`ExceptionIndex::NO_UUID`] when only a name was
    /// known.
    pub uuid: String,
}

impl ExceptionIndex {
    /// `IndexMetadata.INDEX_UUID_NA_VALUE`.
    pub const NO_UUID: &'static str = "_na_";

    /// `setIndex(String)`: an index known by name only.
    pub fn named(name: &str) -> Self {
        Self {
            // ALLOC: one name per failed request.
            name: name.to_owned(),
            // ALLOC: as above.
            uuid: Self::NO_UUID.to_owned(),
        }
    }
}

/// What an exception is set on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetOn {
    /// `setShard`.
    Shard(ExceptionShard),
    /// `setIndex`.
    Index(ExceptionIndex),
}

/// Writes the metadata map (`writeMapOfLists`): a shard's three keys or an
/// index's two, in the order Java 3.10.0's `HashMap` writes them, or an
/// empty map.
pub(crate) fn write(set_on: Option<&SetOn>, out: &mut Output<'_>) -> Result<(), WireError> {
    let shard = match set_on {
        None => return out.count(0),
        Some(SetOn::Index(index)) => {
            return entries(&[(INDEX, &index.name), (UUID, &index.uuid)], out);
        }
        Some(SetOn::Shard(shard)) => shard,
    };
    // ALLOC: the shard's number as text, once an exception written.
    let number = shard.shard.to_string();
    entries(
        &[(INDEX, &shard.index), (SHARD, &number), (UUID, &shard.uuid)],
        out,
    )
}

fn entries(entries: &[(&str, &str)], out: &mut Output<'_>) -> Result<(), WireError> {
    out.count(entries.len())?;
    for (key, value) in entries {
        out.string(key)?;
        out.string_array(&[value])?;
    }
    Ok(())
}

/// Reads the metadata map (`readMapOfLists`), keeping the shard when all
/// three keys name a value and the number is one, the first value of each
/// as Java's `getShardId` takes it, else the index when its two keys name
/// one and no shard key is there; other keys are read past.
pub(crate) fn read(input: &mut Input<'_>) -> Result<Option<SetOn>, WireError> {
    let (mut index, mut uuid, mut shard, mut shard_key) = (None, None, None, false);
    let entries = input.count(2, WHAT)?;
    for _ in 0..entries {
        let key = input.string(WHAT)?;
        // ALLOC: the values of one metadata key, bounded by the frame.
        let mut values = input.string_array(WHAT)?;
        let one = if values.len() == 1 {
            values.pop()
        } else {
            None
        };
        match key.as_str() {
            INDEX => index = one,
            UUID => uuid = one,
            SHARD => {
                shard_key = true;
                shard = one.and_then(|n| n.parse().ok());
            }
            _ => {}
        }
    }
    Ok(match (index, uuid, shard) {
        (Some(index), Some(uuid), Some(shard)) => {
            Some(SetOn::Shard(ExceptionShard { index, uuid, shard }))
        }
        (Some(name), Some(uuid), None) if !shard_key => {
            Some(SetOn::Index(ExceptionIndex { name, uuid }))
        }
        _ => None,
    })
}
