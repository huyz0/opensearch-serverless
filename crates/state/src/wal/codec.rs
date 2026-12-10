//! The frames of the write-ahead log: `len u32 | crc u32 | kind u8 | body`,
//! the length counting kind and body, the CRC covering both.

use crate::command::Op;
use crate::raft::{Entry, HardState};

/// The most a frame's kind and body may hold: a register value at its
/// largest, a key and the fixed fields.
pub const MAX_FRAME: usize = (16 << 20) + (1 << 16);
pub(super) const HEADER: usize = 8;

const KIND_HARD: u8 = 1;
const KIND_ENTRY: u8 = 2;
const KIND_TRUNCATE: u8 = 3;
const KIND_START: u8 = 4;
const KIND_REBASE: u8 = 5;

/// One record of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// The term and vote.
    Hard(HardState),
    /// One entry.
    Entry(Entry),
    /// Every entry at or after this index is gone.
    Truncate(u64),
    /// A segment's first record after the hard state: the log's last index
    /// when it began. Entries up to it live in earlier segments, or in the
    /// snapshot if those were deleted.
    Start(u64),
    /// Every entry is gone and the next one is this index plus one: a
    /// snapshot replaced the log.
    Rebase(u64),
}

fn put_str(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Appends one frame holding `record` to `out`.
pub fn encode(record: &Record, out: &mut Vec<u8>) {
    let start = out.len();
    out.extend_from_slice(&[0; HEADER]);
    match record {
        Record::Hard(h) => {
            out.push(KIND_HARD);
            out.extend_from_slice(&h.term.to_le_bytes());
            out.push(u8::from(h.vote.is_some()));
            out.extend_from_slice(&h.vote.unwrap_or(0).to_le_bytes());
        }
        Record::Truncate(from) => {
            out.push(KIND_TRUNCATE);
            out.extend_from_slice(&from.to_le_bytes());
        }
        Record::Start(at) => {
            out.push(KIND_START);
            out.extend_from_slice(&at.to_le_bytes());
        }
        Record::Rebase(at) => {
            out.push(KIND_REBASE);
            out.extend_from_slice(&at.to_le_bytes());
        }
        Record::Entry(e) => {
            out.push(KIND_ENTRY);
            out.extend_from_slice(&e.term.to_le_bytes());
            out.extend_from_slice(&e.index.to_le_bytes());
            match &e.op {
                Op::Noop => out.push(0),
                Op::Create { key, value, rand } => {
                    out.push(1);
                    put_str(out, key.as_bytes());
                    put_str(out, value);
                    out.extend_from_slice(&rand.to_le_bytes());
                }
                Op::Swap {
                    key,
                    expected,
                    value,
                    rand,
                } => {
                    out.push(2);
                    put_str(out, key.as_bytes());
                    put_str(out, value);
                    out.extend_from_slice(&expected.to_le_bytes());
                    out.extend_from_slice(&rand.to_le_bytes());
                }
                Op::Delete { key, expected } => {
                    out.push(3);
                    put_str(out, key.as_bytes());
                    out.extend_from_slice(&expected.to_le_bytes());
                }
            }
        }
    }
    let body = out.get(start.saturating_add(HEADER)..).unwrap_or(&[]);
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    let crc = crc32fast::hash(body);
    if let Some(h) = out.get_mut(start..start.saturating_add(4)) {
        h.copy_from_slice(&len.to_le_bytes());
    }
    if let Some(h) = out.get_mut(start.saturating_add(4)..start.saturating_add(HEADER)) {
        h.copy_from_slice(&crc.to_le_bytes());
    }
}

/// The header of a frame: its body length and CRC.
pub(super) fn header(bytes: &[u8; HEADER]) -> (usize, u32) {
    let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let crc = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    (usize::try_from(len).unwrap_or(usize::MAX), crc)
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).and_then(|b| b.first().copied())
    }
    fn u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        self.take(usize::try_from(u32::from_le_bytes(b)).ok()?)
    }
}

/// Decodes a frame's kind and body (CRC already checked); `None` if it is
/// malformed.
pub fn decode(body: &[u8]) -> Option<Record> {
    let mut c = Cursor(body);
    let record = match c.u8()? {
        KIND_HARD => {
            let term = c.u64()?;
            let has = c.u8()? == 1;
            let vote = c.u64()?;
            Record::Hard(HardState {
                term,
                vote: has.then_some(vote),
            })
        }
        KIND_TRUNCATE => Record::Truncate(c.u64()?),
        KIND_START => Record::Start(c.u64()?),
        KIND_REBASE => Record::Rebase(c.u64()?),
        KIND_ENTRY => {
            let term = c.u64()?;
            let index = c.u64()?;
            let op = match c.u8()? {
                0 => Op::Noop,
                1 => Op::Create {
                    key: String::from_utf8(c.bytes()?.to_vec()).ok()?,
                    value: c.bytes()?.to_vec(),
                    rand: c.u64()?,
                },
                2 => Op::Swap {
                    key: String::from_utf8(c.bytes()?.to_vec()).ok()?,
                    value: c.bytes()?.to_vec(),
                    expected: c.u64()?,
                    rand: c.u64()?,
                },
                3 => Op::Delete {
                    key: String::from_utf8(c.bytes()?.to_vec()).ok()?,
                    expected: c.u64()?,
                },
                _ => return None,
            };
            Record::Entry(Entry { term, index, op })
        }
        _ => return None,
    };
    c.0.is_empty().then_some(record)
}
