//! A stock copy's shard state file, as Java writes it
//! (`ShardStateMetadata` in `MetadataStateFormat` at 3.10.0): whether the
//! copy was a primary, its index's uuid and its allocation id, under
//! `_state/state-<generation>.st` in the copy's directory. The gateway
//! allocator asks a node for it after a restart or a rejoin, to find the
//! in-sync copies of a shard no node holds open.
//!
//! The file's frame and generations are `state_file`'s.

use std::io;
use std::path::Path;

use oss_format::SmileLimits;
use serde_json::Value;

use super::state_file::Format;
#[cfg(test)]
use super::state_file::STATE_DIR;
#[cfg(test)]
use super::state_file::{FOOTER_MAGIC, HEADER_MAGIC, SMILE, VERSION};

/// The largest state file read: a few short strings.
const MAX_FILE: u64 = 64 * 1024;

/// What a copy's state file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShardState {
    /// Whether the copy was a primary.
    pub(crate) primary: bool,
    /// Its index's uuid.
    pub(crate) index_uuid: String,
    /// Its allocation id, when it had one.
    pub(crate) allocation_id: Option<String>,
}

/// The SMILE limits a state file is read and written under.
fn limits() -> SmileLimits {
    SmileLimits {
        depth: 4,
        string_bytes: 4096,
        output_bytes: usize::try_from(MAX_FILE).unwrap_or(usize::MAX),
        ..SmileLimits::default()
    }
}

/// The shard state's files.
fn format() -> Format {
    Format {
        prefix: "state-",
        limits: limits(),
    }
}

/// The bytes of `state`'s file.
///
/// # Errors
///
/// A string the SMILE writer refuses.
pub(crate) fn encode(state: &ShardState) -> Result<Vec<u8>, String> {
    // Written by hand: Java's fields in Java's order.
    let quoted = |text: &str| serde_json::to_string(text).map_err(|e| e.to_string());
    let mut json = format!(
        r#"{{"primary":{},"index_uuid":{}"#,
        state.primary,
        quoted(&state.index_uuid)?
    );
    if let Some(id) = &state.allocation_id {
        json.push_str(&format!(r#","allocation_id":{{"id":{}}}"#, quoted(id)?));
    }
    json.push('}');
    format().encode(json.as_bytes())
}

/// What the file `bytes` says.
#[cfg(test)]
///
/// # Errors
///
/// A checksum, header, content type or document that is not a state's.
pub(crate) fn decode(bytes: &[u8]) -> Result<ShardState, String> {
    document(&format().decode(bytes)?)
}

/// What the JSON document `json` of a state file says.
fn document(json: &[u8]) -> Result<ShardState, String> {
    let document: Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let primary = document
        .get("primary")
        .and_then(Value::as_bool)
        .ok_or("no [primary]")?;
    let index_uuid = document
        .get("index_uuid")
        .and_then(Value::as_str)
        .ok_or("no [index_uuid]")?
        .to_owned();
    let allocation_id = match document.get("allocation_id") {
        None | Some(Value::Null) => None,
        Some(allocation) => Some(
            allocation
                .get("id")
                .and_then(Value::as_str)
                .ok_or("an [allocation_id] with no [id]")?
                .to_owned(),
        ),
    };
    Ok(ShardState {
        primary,
        index_uuid,
        allocation_id,
    })
}

/// The state of the copy in `dir`: its newest generation, `None` when it
/// has none.
///
/// # Errors
///
/// The disk, or a newest file that does not read.
pub(crate) fn read(dir: &Path) -> io::Result<Option<ShardState>> {
    format().read(dir, document)
}

/// Writes `state` as the copy in `dir`'s newest state, unless it is that
/// already, and removes the older generations.
///
/// # Errors
///
/// The disk, or a state the encoder refuses.
pub(crate) fn write(dir: &Path, state: &ShardState) -> io::Result<()> {
    let bytes = encode(state).map_err(io::Error::other)?;
    format().write(dir, &bytes, |json| document(json).as_ref() == Ok(state))
}

#[cfg(test)]
#[path = "shard_state_tests.rs"]
mod tests;
