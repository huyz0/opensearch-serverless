//! The `lifecycle` point's bytes: one event in, nothing out
//! (docs/specs/plugin-system AC-5, AC-17).
//!
//! Little-endian, length-prefixed, version byte first, the same rules as the
//! `rest` point: every length is checked against a ceiling before anything is
//! allocated, and a decode refuses trailing bytes.

use crate::rest::CodecError;

const VERSION: u8 = 1;
/// The version of an event that carries `data`.
const VERSION_DATA: u8 = 2;
/// The most bytes of the event's kind, tenant or index.
pub const MAX_PART_BYTES: usize = 1024;
/// The most bytes of an event's `data`.
pub const MAX_DATA_BYTES: usize = 8 * 1024;

/// One thing that happened on the node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The kind, one of the manifest's event names.
    pub kind: String,
    /// The tenant it happened to, empty when it is the node's.
    pub tenant: String,
    /// The index it happened to, empty when it is the node's.
    pub index: String,
    /// When, in milliseconds since the epoch.
    pub at_ms: u64,
    /// What the event carries besides its kind, empty for most: the
    /// settings of a plugin for `settings.changed`, as one JSON object.
    pub data: String,
}

fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], CodecError> {
    if bytes.len() < n {
        return Err(CodecError::Short);
    }
    let (head, rest) = bytes.split_at(n);
    *bytes = rest;
    Ok(head)
}

fn part(bytes: &mut &[u8], max: usize) -> Result<String, CodecError> {
    let b = take(bytes, 2)?;
    let n = usize::from(u16::from_le_bytes([
        b.first().copied().unwrap_or(0),
        b.get(1).copied().unwrap_or(0),
    ]));
    if n > max {
        return Err(CodecError::Bound);
    }
    let raw = take(bytes, n)?;
    // ALLOC: at most `max`, checked above.
    std::str::from_utf8(raw)
        .map(str::to_owned)
        .map_err(|_| CodecError::Text)
}

impl Event {
    /// The event's bytes.
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: one event, three short parts and a timestamp.
        let versioned = if self.data.is_empty() {
            VERSION
        } else {
            VERSION_DATA
        };
        let mut out = vec![versioned];
        put(&mut out, &self.kind);
        put(&mut out, &self.tenant);
        put(&mut out, &self.index);
        out.extend_from_slice(&self.at_ms.to_le_bytes());
        if versioned == VERSION_DATA {
            put(&mut out, &self.data);
        }
        out
    }

    /// An event from bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CodecError> {
        let mut i = bytes;
        let version = take(&mut i, 1)?.first().copied();
        if version != Some(VERSION) && version != Some(VERSION_DATA) {
            return Err(CodecError::Version);
        }
        let kind = part(&mut i, MAX_PART_BYTES)?;
        let tenant = part(&mut i, MAX_PART_BYTES)?;
        let index = part(&mut i, MAX_PART_BYTES)?;
        let mut at = [0_u8; 8];
        at.copy_from_slice(take(&mut i, 8)?);
        let data = if version == Some(VERSION_DATA) {
            part(&mut i, MAX_DATA_BYTES)?
        } else {
            String::new()
        };
        if !i.is_empty() {
            return Err(CodecError::Trailing);
        }
        Ok(Self {
            kind,
            tenant,
            index,
            at_ms: u64::from_le_bytes(at),
            data,
        })
    }
}
