//! A stock copy's shard state file, as Java writes it
//! (`ShardStateMetadata` in `MetadataStateFormat` at 3.10.0): whether the
//! copy was a primary, its index's uuid and its allocation id, under
//! `_state/state-<generation>.st` in the copy's directory. The gateway
//! allocator asks a node for it after a restart or a rejoin, to find the
//! in-sync copies of a shard no node holds open.
//!
//! The file is Lucene's codec header (`state`, version 1), the content
//! type as an int (SMILE, which Java requires), the SMILE document, and
//! Lucene's footer, whose CRC covers every byte before it. A new state is
//! written as the next generation to a temporary file, synced, renamed and
//! the directory synced; the other generations and any temporary file left
//! by a crash are then removed, a removal that fails only logged
//! (`writeAndCleanup`). The newest generation is the copy's state; one that
//! does not read is an error, as Java's; one removed while it was read is
//! looked for again once.

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use oss_format::{SmileLimits, smile_from_json, smile_to_json};
use serde_json::Value;

/// The directory under a copy's directory holding its state files.
pub(super) const STATE_DIR: &str = "_state";
/// The prefix and suffix of a state file's name.
const PREFIX: &str = "state-";
const SUFFIX: &str = ".st";
/// Lucene's codec header and footer magics (`CodecUtil`).
const HEADER_MAGIC: u32 = 0x3fd7_6c17;
const FOOTER_MAGIC: u32 = !HEADER_MAGIC;
/// The codec name and version `MetadataStateFormat` writes.
const CODEC: &str = "state";
const VERSION: u32 = 1;
/// `XContentType.SMILE.index()`, the only content type Java reads back.
const SMILE: u32 = 1;
/// The footer: its magic, the algorithm id and the CRC as a long.
const FOOTER_BYTES: usize = 16;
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
    let json = json.into_bytes();
    // ALLOC: one small file a state written.
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&HEADER_MAGIC.to_be_bytes());
    // A name under 128 bytes has a one-byte length.
    out.push(u8::try_from(CODEC.len()).unwrap_or(0));
    out.extend_from_slice(CODEC.as_bytes());
    out.extend_from_slice(&VERSION.to_be_bytes());
    out.extend_from_slice(&SMILE.to_be_bytes());
    smile_from_json(&json, &limits(), &mut out).map_err(|e| e.to_string())?;
    out.extend_from_slice(&FOOTER_MAGIC.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&u64::from(crc).to_be_bytes());
    Ok(out)
}

/// The four bytes at `at` of `bytes` as a big-endian int.
fn int_at(bytes: &[u8], at: usize) -> Option<u32> {
    let four: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(four))
}

/// What the file `bytes` says.
///
/// # Errors
///
/// A checksum, header, content type or document that is not a state's.
pub(crate) fn decode(bytes: &[u8]) -> Result<ShardState, String> {
    let body_end = bytes
        .len()
        .checked_sub(FOOTER_BYTES)
        .ok_or("too short for a footer")?;
    let crc_at = bytes.len().saturating_sub(8);
    let stored: [u8; 8] = bytes
        .get(crc_at..)
        .and_then(|b| b.try_into().ok())
        .ok_or("too short for a checksum")?;
    let covered = bytes.get(..crc_at).unwrap_or_default();
    if u64::from_be_bytes(stored) != u64::from(crc32fast::hash(covered)) {
        return Err("checksum failed".to_owned());
    }
    if int_at(bytes, body_end) != Some(FOOTER_MAGIC) {
        return Err("no codec footer".to_owned());
    }
    if int_at(bytes, 0) != Some(HEADER_MAGIC) {
        return Err("no codec header".to_owned());
    }
    let name_len = usize::from(*bytes.get(4).ok_or("no codec name")?);
    let name_end = 5usize.saturating_add(name_len);
    if bytes.get(5..name_end) != Some(CODEC.as_bytes()) {
        return Err(format!("not a [{CODEC}] codec"));
    }
    match int_at(bytes, name_end) {
        Some(VERSION) => {}
        other => return Err(format!("codec version {other:?}, not {VERSION}")),
    }
    let content_at = name_end.saturating_add(4);
    match int_at(bytes, content_at) {
        Some(SMILE) => {}
        other => return Err(format!("content type {other:?}, not SMILE")),
    }
    let smile = bytes
        .get(content_at.saturating_add(4)..body_end)
        .ok_or("no document")?;
    // ALLOC: one small document a state read.
    let mut json = Vec::new();
    smile_to_json(smile, &limits(), &mut json).map_err(|e| e.to_string())?;
    let document: Value = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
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

/// The generation a state file's `name` holds, if it is one.
fn generation(name: &str) -> Option<u64> {
    name.strip_prefix(PREFIX)?
        .strip_suffix(SUFFIX)?
        .parse()
        .ok()
}

/// The state files under `dir`'s state directory, by generation; none when
/// it has no such directory.
fn generations(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let entries = match fs::read_dir(dir.join(STATE_DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    // ALLOC: one entry a state file, at most a few.
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(n) = entry.file_name().to_str().and_then(generation) {
            found.push((n, entry.path()));
        }
    }
    found.sort_unstable_by_key(|(n, _)| *n);
    Ok(found)
}

/// The bytes of the state file at `path`, refused past [`MAX_FILE`].
fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_FILE {
        return Err(io::Error::other(format!(
            "{}: {len} bytes, past a state's {MAX_FILE}",
            path.display()
        )));
    }
    // ALLOC: one state file, at most MAX_FILE.
    let mut bytes = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    let mut file = file;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The state of the copy in `dir`: its newest generation, `None` when it
/// has none.
///
/// # Errors
///
/// The disk, or a newest file that does not read.
pub(crate) fn read(dir: &Path) -> io::Result<Option<ShardState>> {
    let mut again = true;
    let (newest, bytes) = loop {
        let Some((_, newest)) = generations(dir)?.pop() else {
            return Ok(None);
        };
        match read_bounded(&newest) {
            // A newer generation's write removed it after the listing.
            Err(e) if e.kind() == io::ErrorKind::NotFound && again => again = false,
            read => break (newest, read?),
        }
    };
    decode(&bytes)
        .map(Some)
        .map_err(|why| io::Error::other(format!("{}: {why}", newest.display())))
}

/// Writes `state` as the copy in `dir`'s newest state, unless it is that
/// already, and removes the older generations.
///
/// # Errors
///
/// The disk, or a state the encoder refuses.
pub(crate) fn write(dir: &Path, state: &ShardState) -> io::Result<()> {
    let found = generations(dir)?;
    if let Some((_, newest)) = found.last()
        && read_bounded(newest)
            .ok()
            .and_then(|b| decode(&b).ok())
            .as_ref()
            == Some(state)
    {
        return Ok(());
    }
    let next = found.last().map_or(0, |(n, _)| n.saturating_add(1));
    let bytes = encode(state).map_err(io::Error::other)?;
    let states = dir.join(STATE_DIR);
    fs::create_dir_all(&states)?;
    let name = format!("{PREFIX}{next}{SUFFIX}");
    let tmp = states.join(format!("{name}.tmp"));
    {
        let mut file = File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, states.join(&name))?;
    File::open(&states)?.sync_all()?;
    // The new state is durable: what is left only takes room.
    for entry in fs::read_dir(&states)?.filter_map(Result::ok) {
        let file = entry.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        let stale = file != name
            && file.starts_with(PREFIX)
            && (generation(file).is_some() || file.ends_with(".tmp"));
        if stale && let Err(e) = fs::remove_file(entry.path()) {
            oss_obs::warn!(
                "an old stock shard state stays",
                path = entry.path().display().to_string().as_str(),
                error = e.to_string().as_str()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "shard_state_tests.rs"]
mod tests;
