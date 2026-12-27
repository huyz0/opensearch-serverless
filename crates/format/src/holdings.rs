//! Holdings records (docs/specs/ebs-holdings): which shards a node holds a
//! copy of, in EBS mode, so a lost node's shards are repaired by reading
//! its record alone.
//!
//! New in the Rust node; the Java shell never reads it. Every key is under
//! the deployment's base, which is empty or ends in `/`:
//!
//! | key | what |
//! |---|---|
//! | `cluster/holdings/v2/<node id>/owner` | the ephemeral id of the process that owns the record |
//! | `cluster/holdings/v2/<node id>/summary` | which chunks may name a shard (`holdings_summary`) |
//! | `cluster/holdings/v2/<node id>/<chunk>` | chunk `0000` to `1023`: a line `owner <ephemeral id>`, then one line a shard in byte order of its name: the name (`<uuid>/<n>`), then ` <index>` once the holder knows the index's name (docs/specs/ebs-repair-walk) |
//!
//! `v2` names the layout, so a later chunk count is a new prefix, not a
//! migration in place.

use std::fmt::Write;

use crate::error::{FormatError, corrupt};
use crate::members::{check_base, check_node_id};

const KEY: &str = "holdings key";
const CHUNK: &str = "holdings chunk";
const OWNER: &str = "holdings owner";

/// Where under a deployment's base the holdings records are.
pub const HOLDINGS_PREFIX: &str = "cluster/holdings/v2/";

/// Registers a node's record is split into.
pub const HOLDINGS_CHUNKS: usize = 1024;

/// The longest shard name a record holds.
pub const MAX_HOLDING_NAME: usize = 512;

/// The longest ephemeral id that can own a record.
pub const MAX_EPHEMERAL_BYTES: usize = 128;

/// The longest index name a record line carries, as stock's index names.
pub const MAX_HOLDING_INDEX: usize = 255;

/// The first line of a chunk starts with this, then the owner's id.
const OWNER_LINE: &str = "owner ";

/// Refuses a shard name a record cannot hold: empty, past
/// [`MAX_HOLDING_NAME`], or with a space or control character.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for such a name.
pub fn check_holding_name(name: &str) -> Result<(), FormatError> {
    if name.is_empty()
        || name.len() > MAX_HOLDING_NAME
        || name.chars().any(|c| c == ' ' || c.is_control())
    {
        return Err(corrupt(
            CHUNK,
            "a shard name is 1 to 512 bytes with no space or control character",
        ));
    }
    Ok(())
}

/// Refuses an index name a record line cannot carry: empty, past
/// [`MAX_HOLDING_INDEX`], or with a space, a control character or a
/// character stock refuses in index names (`\ / * ? " < > | , # :`).
///
/// # Errors
///
/// [`FormatError::Corrupt`] for such a name.
pub fn check_holding_index(index: &str) -> Result<(), FormatError> {
    if index.is_empty()
        || index.len() > MAX_HOLDING_INDEX
        || index
            .chars()
            .any(|c| c.is_control() || " \\/*?\"<>|,#:".contains(c))
    {
        return Err(corrupt(
            CHUNK,
            "an index name is 1 to 255 bytes with no space, control or reserved character",
        ));
    }
    Ok(())
}

/// Refuses a record line: a shard name, then optionally a space and its
/// index's name, each checked.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for such a line.
pub fn check_holding_line(line: &str) -> Result<(), FormatError> {
    match line.split_once(' ') {
        Some((shard, index)) => {
            check_holding_name(shard)?;
            check_holding_index(index)
        }
        None => check_holding_name(line),
    }
}

/// A record line's shard name, the key it is matched and ordered by.
#[must_use]
pub fn holding_key(line: &str) -> &str {
    line.split_once(' ').map_or(line, |(shard, _)| shard)
}

/// A record line's index name, when it carries one.
#[must_use]
pub fn holding_index(line: &str) -> Option<&str> {
    line.split_once(' ').map(|(_, index)| index)
}

/// The record line for `shard` of index `index`: the shard alone when the
/// index is unknown or a line cannot carry it.
#[must_use]
pub fn holding_line(shard: &str, index: Option<&str>) -> String {
    match index.filter(|i| check_holding_index(i).is_ok()) {
        // ALLOC: one record line, at most 768 bytes.
        Some(index) => format!("{shard} {index}"),
        // ALLOC: one record line, at most 512 bytes.
        None => shard.to_owned(),
    }
}

/// Refuses an ephemeral id that cannot own a record: empty, past
/// [`MAX_EPHEMERAL_BYTES`], or with a space or control character.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for such an id.
pub fn check_ephemeral(id: &str) -> Result<(), FormatError> {
    if id.is_empty() || id.len() > MAX_EPHEMERAL_BYTES || id.bytes().any(|b| b <= b' ' || b == 0x7f)
    {
        return Err(corrupt(
            OWNER,
            "an ephemeral id is 1 to 128 bytes with no space or control character",
        ));
    }
    Ok(())
}

fn node_prefix(base: &str, node_id: &str) -> Result<String, FormatError> {
    check_base(base).map_err(|_| corrupt(KEY, "a base is empty or ends in '/'"))?;
    check_node_id(node_id)?;
    // ALLOC: one key, the length of its parts and room for a chunk number.
    let mut key =
        String::with_capacity(base.len().saturating_add(node_id.len()).saturating_add(26));
    key.push_str(base);
    key.push_str(HOLDINGS_PREFIX);
    key.push_str(node_id);
    key.push('/');
    Ok(key)
}

/// The key of the register naming the process that owns `node_id`'s record.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in
/// `/`, or a node id [`check_node_id`] refuses.
pub fn holdings_owner_key(base: &str, node_id: &str) -> Result<String, FormatError> {
    let mut key = node_prefix(base, node_id)?;
    key.push_str("owner");
    Ok(key)
}

/// The key of chunk `chunk` of `node_id`'s record.
///
/// # Errors
///
/// As [`holdings_owner_key`], and for a chunk past [`HOLDINGS_CHUNKS`].
pub fn holdings_chunk_key(base: &str, node_id: &str, chunk: usize) -> Result<String, FormatError> {
    if chunk >= HOLDINGS_CHUNKS {
        return Err(corrupt(KEY, "a chunk is below 1024"));
    }
    let mut key = node_prefix(base, node_id)?;
    let _ = write!(key, "{chunk:04}");
    Ok(key)
}

/// The owner register's value: the owner's ephemeral id.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for bytes that are not an id
/// [`check_ephemeral`] accepts.
pub fn decode_holdings_owner(bytes: &[u8]) -> Result<&str, FormatError> {
    let id = std::str::from_utf8(bytes).map_err(|_| corrupt(OWNER, "the owner is not UTF-8"))?;
    check_ephemeral(id)?;
    Ok(id)
}

/// The error for an owner register too long to be an ephemeral id.
#[must_use]
pub const fn holdings_owner_too_long() -> FormatError {
    corrupt(OWNER, "an owner is at most 128 bytes")
}

/// One decoded chunk, borrowing the bytes it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingsChunk<'a> {
    /// The ephemeral id of the process that last wrote the chunk.
    pub owner: &'a str,
    /// The record lines (a shard name, then its index's when known), in
    /// byte order of their shard names, no name repeated.
    pub shards: Vec<&'a str>,
}

/// Reads a chunk's value.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for bytes that are not UTF-8, a first line that
/// is not `owner <ephemeral id>`, a bad line, shard names out of order or
/// repeated, or a value not ending in a newline.
pub fn decode_holdings_chunk(bytes: &[u8]) -> Result<HoldingsChunk<'_>, FormatError> {
    let text = std::str::from_utf8(bytes).map_err(|_| corrupt(CHUNK, "a chunk is not UTF-8"))?;
    let body = text
        .strip_suffix('\n')
        .ok_or(corrupt(CHUNK, "a chunk ends in a newline"))?;
    let mut lines = body.split('\n');
    let owner = lines
        .next()
        .and_then(|line| line.strip_prefix(OWNER_LINE))
        .ok_or(corrupt(CHUNK, "a chunk starts with its owner"))?;
    check_ephemeral(owner)?;
    // ALLOC: one borrowed name a line of one register value.
    let mut shards: Vec<&str> = Vec::new();
    for name in lines {
        check_holding_line(name)?;
        if shards
            .last()
            .is_some_and(|last| holding_key(last) >= holding_key(name))
        {
            return Err(corrupt(
                CHUNK,
                "a chunk's names are in order with no repeat",
            ));
        }
        shards.push(name);
    }
    Ok(HoldingsChunk { owner, shards })
}

/// A chunk's value: the owner line, then `shards`, record lines the caller
/// gives in byte order of their shard names with no name repeated, each
/// one [`check_holding_line`] accepts.
#[must_use]
pub fn encode_holdings_chunk<'a>(
    owner: &str,
    shards: impl Iterator<Item = &'a str> + Clone,
) -> String {
    let names = shards.clone().fold(0usize, |sum, s| {
        sum.saturating_add(s.len()).saturating_add(1)
    });
    let len = names
        .saturating_add(OWNER_LINE.len())
        .saturating_add(owner.len())
        .saturating_add(1);
    // ALLOC: one register value, which the caller checks against its store's bound.
    let mut value = String::with_capacity(len);
    value.push_str(OWNER_LINE);
    value.push_str(owner);
    value.push('\n');
    for shard in shards {
        value.push_str(shard);
        value.push('\n');
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_under_the_base_and_the_versioned_prefix() {
        assert_eq!(
            holdings_owner_key("b/", "n1").unwrap(),
            "b/cluster/holdings/v2/n1/owner"
        );
        assert_eq!(
            holdings_chunk_key("", "n1", 7).unwrap(),
            "cluster/holdings/v2/n1/0007"
        );
        assert_eq!(
            holdings_chunk_key("b/", "n1", 1023).unwrap(),
            "b/cluster/holdings/v2/n1/1023"
        );
        assert!(holdings_chunk_key("b/", "n1", 1024).is_err());
        assert!(holdings_owner_key("b", "n1").is_err());
        assert!(holdings_owner_key("b/", "a/b").is_err());
        assert!(holdings_owner_key("b/", "").is_err());
    }

    #[test]
    fn a_chunk_round_trips_and_bad_ones_are_refused() {
        let value = encode_holdings_chunk("e1", ["a/0", "b/1"].into_iter());
        assert_eq!(value, "owner e1\na/0\nb/1\n");
        let chunk = decode_holdings_chunk(value.as_bytes()).unwrap();
        assert_eq!(
            chunk,
            HoldingsChunk {
                owner: "e1",
                shards: vec!["a/0", "b/1"]
            }
        );
        assert_eq!(
            decode_holdings_chunk(b"owner e1\n").unwrap().shards,
            Vec::<&str>::new()
        );
        for bad in [
            &b"owner e1"[..],
            b"e1\na/0\n",
            b"owner \n",
            b"owner e1\nb/0\na/0\n",
            b"owner e1\na/0\na/0\n",
            b"owner e1\n\n",
            b"owner e1\na\tb\n",
            b"owner e1\n\xff\n",
        ] {
            assert!(decode_holdings_chunk(bad).is_err(), "{bad:?}");
        }
    }

    // docs/specs/ebs-repair-walk AC-1
    #[test]
    fn lines_carry_an_index_name_and_are_ordered_by_shard_name() {
        let value = encode_holdings_chunk("e1", ["a/0 logs", "a/1", "b/0 x-2"].into_iter());
        let chunk = decode_holdings_chunk(value.as_bytes()).unwrap();
        assert_eq!(chunk.shards, ["a/0 logs", "a/1", "b/0 x-2"]);
        assert_eq!(holding_key("a/0 logs"), "a/0");
        assert_eq!(holding_index("a/0 logs"), Some("logs"));
        assert_eq!((holding_key("a/1"), holding_index("a/1")), ("a/1", None));
        assert_eq!(holding_line("a/0", Some("logs")), "a/0 logs");
        assert_eq!(holding_line("a/0", None), "a/0");
        assert_eq!(
            holding_line("a/0", Some("a b")),
            "a/0",
            "a name no line carries"
        );
        let long = "i".repeat(MAX_HOLDING_INDEX);
        assert!(check_holding_line(&format!("a/0 {long}")).is_ok());
        for bad in [
            // One shard twice, named or not, and out of order by shard.
            &b"owner e1
a/0 x
a/0 y
"[..],
            b"owner e1
a/0
a/0 y
",
            b"owner e1
a/1 a
a/0 z
",
            // A space in the index, an empty index, a space in the shard.
            b"owner e1
a/0 x y
",
            b"owner e1
a/0 
",
            b"owner e1
 a/0
",
        ] {
            assert!(decode_holdings_chunk(bad).is_err(), "{bad:?}");
        }
        let longer = format!("a/0 {long}i");
        assert!(check_holding_line(&longer).is_err());
        assert!(check_holding_name("a 0").is_err());
        for bad in ["a/b", "a:b", "a,b", "a*", "a\\b"] {
            assert!(check_holding_index(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_and_ids_are_checked() {
        let long = "x".repeat(MAX_HOLDING_NAME);
        assert!(check_holding_name(&long).is_ok());
        let longer = "x".repeat(MAX_HOLDING_NAME.saturating_add(1));
        for bad in ["", "a\nb", "a\r", "a\tb", longer.as_str()] {
            assert!(check_holding_name(bad).is_err(), "{bad:?}");
        }
        let id = "e".repeat(MAX_EPHEMERAL_BYTES);
        assert_eq!(decode_holdings_owner(id.as_bytes()).unwrap(), id);
        let too_long = "e".repeat(MAX_EPHEMERAL_BYTES.saturating_add(1));
        for bad in ["", "a b", "a\n", "a\x7f", too_long.as_str()] {
            assert!(check_ephemeral(bad).is_err(), "{bad:?}");
        }
        assert!(decode_holdings_owner(b"\xff").is_err());
    }
}
