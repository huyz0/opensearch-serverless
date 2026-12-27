//! The shard an OpenSearch exception is set on (`OpenSearchException.setShard`),
//! carried in its metadata map as `opensearch.index`, `opensearch.shard` and
//! `opensearch.index_uuid`. A Java coordinator's REST answer shows them as
//! the error's `index`, `shard` and `index_uuid`. An exception set on an
//! index alone (`setIndex`: an index not found) and the
//! `opensearch.resource.*` keys are read past, not kept.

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

/// Writes the metadata map (`writeMapOfLists`): the shard's three keys, in
/// the order Java 3.10.0's `HashMap` writes them, or an empty map.
pub(crate) fn write(shard: Option<&ExceptionShard>, out: &mut Output<'_>) -> Result<(), WireError> {
    let Some(shard) = shard else {
        return out.count(0);
    };
    // ALLOC: the shard's number as text, once an exception written.
    let number = shard.shard.to_string();
    let entries = [
        (INDEX, shard.index.as_str()),
        (SHARD, number.as_str()),
        (UUID, shard.uuid.as_str()),
    ];
    out.count(entries.len())?;
    for (key, value) in entries {
        out.string(key)?;
        out.string_array(&[value])?;
    }
    Ok(())
}

/// Reads the metadata map (`readMapOfLists`), keeping the shard when all
/// three keys name a value and the number is one, the first value of each
/// as Java's `getShardId` takes it; other keys are read past.
pub(crate) fn read(input: &mut Input<'_>) -> Result<Option<ExceptionShard>, WireError> {
    let (mut index, mut uuid, mut shard) = (None, None, None);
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
            SHARD => shard = one.and_then(|n| n.parse().ok()),
            _ => {}
        }
    }
    Ok(match (index, uuid, shard) {
        (Some(index), Some(uuid), Some(shard)) => Some(ExceptionShard { index, uuid, shard }),
        _ => None,
    })
}
