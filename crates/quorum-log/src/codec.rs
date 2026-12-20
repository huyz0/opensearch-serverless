//! The journal's frames and records.
//!
//! A frame is its payload's length and CRC-32, each a little-endian `u32`,
//! then the payload: a tag byte and the record's fields, little-endian.
//! Optional numbers (`lac`, floor, highest epoch) are stored plus one, so
//! zero stands for none. Strings are a `u16` length and UTF-8 bytes.

use crate::state::{EpochMeta, Forgot, WriterMeta};

/// One writer's state in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriterSnapshot<'a> {
    /// The writer node.
    pub name: &'a str,
    /// Its fencing state.
    pub meta: WriterMeta,
    /// What its register no longer lists, as of the last forget.
    pub forgot: Option<Forgot>,
    /// Its live epochs.
    pub epochs: Vec<(u64, EpochMeta)>,
}

/// Bytes before a frame's payload.
pub(crate) const FRAME_HEAD: usize = 8;

/// The largest log frame an entry may hold (`TooLarge` past it).
pub const MAX_FRAME: usize = 16 << 20;

/// The longest writer name.
pub const MAX_WRITER_NAME: usize = 255;

/// The largest payload a journal frame may carry: an entry of
/// [`MAX_FRAME`] bytes with its fields, or a snapshot of every writer.
pub(crate) const MAX_RECORD: usize = MAX_FRAME + (1 << 20);

/// Starts every segment's header record.
pub(crate) const MAGIC: u32 = 0x5157_4c31;

const TAG_HEADER: u8 = 1;
const TAG_SNAPSHOT: u8 = 2;
const TAG_EPOCH: u8 = 3;
const TAG_ENTRY: u8 = 4;
const TAG_RAISE: u8 = 5;
const TAG_FORGET: u8 = 6;
/// A snapshot whose writers carry what they forgot; tag 2 (written before
/// forgetting existed) decodes with nothing forgotten.
const TAG_SNAPSHOT_FORGOT: u8 = 7;

/// One journal record, borrowed from a payload when decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Record<'a> {
    /// A segment's first record.
    Header { incarnation: [u8; 16], seq: u64 },
    /// Every writer's state as of the segment's start.
    Snapshot(Vec<WriterSnapshot<'a>>),
    /// A writer's highest epoch or floor moved.
    Epoch { writer: &'a str, meta: WriterMeta },
    /// An entry held (appended, recovered or moved by compaction).
    Entry {
        writer: &'a str,
        epoch: u64,
        ordinal: u64,
        start: u64,
        lac: Option<u64>,
        trim: u64,
        bytes: &'a [u8],
    },
    /// `lac` or trim raised by a request that held no new entry.
    Raise {
        writer: &'a str,
        epoch: u64,
        lac: Option<u64>,
        trim: u64,
    },
    /// Epochs of a writer dropped (their entries with them) and its
    /// fencing state set, so the dropped epochs are never re-created.
    Forget {
        writer: &'a str,
        forgot: Forgot,
        epochs: Vec<u64>,
    },
}

/// Appends one frame holding `record`.
pub(crate) fn encode(out: &mut Vec<u8>, record: &Record<'_>) {
    let start = out.len();
    out.extend_from_slice(&[0; FRAME_HEAD]);
    match record {
        Record::Header { incarnation, seq } => {
            out.push(TAG_HEADER);
            out.extend_from_slice(&MAGIC.to_le_bytes());
            out.extend_from_slice(incarnation);
            put_u64(out, *seq);
        }
        Record::Snapshot(writers) => {
            // Tag 2 while nothing is forgotten: a journal that never forgot
            // still opens under a build from before forgetting.
            let forgot = writers.iter().any(|w| w.forgot.is_some());
            out.push(if forgot {
                TAG_SNAPSHOT_FORGOT
            } else {
                TAG_SNAPSHOT
            });
            put_u32(out, writers.len());
            for w in writers {
                put_str(out, w.name);
                put_writer(out, w.meta);
                if forgot {
                    put_opt(out, w.forgot.as_ref().map(|f| f.through));
                    if let Some(f) = &w.forgot {
                        put_epochs(out, &f.kept);
                    }
                }
                put_u32(out, w.epochs.len());
                for (epoch, e) in &w.epochs {
                    put_u64(out, *epoch);
                    put_u64(out, e.start);
                    put_u64(out, e.last);
                    put_opt(out, e.lac);
                    put_u64(out, e.trim);
                }
            }
        }
        Record::Epoch { writer, meta } => {
            out.push(TAG_EPOCH);
            put_str(out, writer);
            put_writer(out, *meta);
        }
        Record::Entry {
            writer,
            epoch,
            ordinal,
            start,
            lac,
            trim,
            bytes,
        } => {
            out.push(TAG_ENTRY);
            put_str(out, writer);
            put_u64(out, *epoch);
            put_u64(out, *ordinal);
            put_u64(out, *start);
            put_opt(out, *lac);
            put_u64(out, *trim);
            out.extend_from_slice(bytes);
        }
        Record::Raise {
            writer,
            epoch,
            lac,
            trim,
        } => {
            out.push(TAG_RAISE);
            put_str(out, writer);
            put_u64(out, *epoch);
            put_opt(out, *lac);
            put_u64(out, *trim);
        }
        Record::Forget {
            writer,
            forgot,
            epochs,
        } => {
            out.push(TAG_FORGET);
            put_str(out, writer);
            put_u64(out, forgot.through);
            put_epochs(out, &forgot.kept);
            put_epochs(out, epochs);
        }
    }
    let payload = out
        .get(start.saturating_add(FRAME_HEAD)..)
        .unwrap_or_default();
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let crc = crc32fast::hash(payload);
    if let Some(head) = out.get_mut(start..start.saturating_add(FRAME_HEAD)) {
        head[..4].copy_from_slice(&len.to_le_bytes());
        head[4..].copy_from_slice(&crc.to_le_bytes());
    }
}

/// The bytes [`encode`] writes for an entry record before its frame
/// bytes, so a caller can place the entry's bytes in the file.
pub(crate) fn entry_prefix(writer: &str) -> usize {
    // Head, tag, name length, name, five numbers.
    FRAME_HEAD
        .saturating_add(3)
        .saturating_add(writer.len())
        .saturating_add(40)
}

/// The payload length and CRC-32 a frame head holds.
pub(crate) fn head(bytes: &[u8; FRAME_HEAD]) -> (usize, u32) {
    let [l0, l1, l2, l3, c0, c1, c2, c3] = *bytes;
    (
        u32::from_le_bytes([l0, l1, l2, l3]) as usize,
        u32::from_le_bytes([c0, c1, c2, c3]),
    )
}

/// Decodes one payload; `None` if it is not a record this crate writes.
pub(crate) fn decode(payload: &[u8]) -> Option<Record<'_>> {
    let mut r = Reader(payload);
    let record = match r.u8()? {
        TAG_HEADER => {
            if r.u32()? != MAGIC {
                return None;
            }
            let incarnation = r.take(16)?.try_into().ok()?;
            Record::Header {
                incarnation,
                seq: r.u64()?,
            }
        }
        tag @ (TAG_SNAPSHOT | TAG_SNAPSHOT_FORGOT) => {
            let n = r.u32()?;
            let mut writers = Vec::new();
            for _ in 0..n {
                let name = r.str()?;
                let meta = r.writer()?;
                let through = if tag == TAG_SNAPSHOT_FORGOT {
                    r.opt()?
                } else {
                    None
                };
                let forgot = match through {
                    Some(through) => Some(Forgot {
                        through,
                        kept: r.epochs()?,
                    }),
                    None => None,
                };
                let count = r.u32()?;
                let mut epochs = Vec::new();
                for _ in 0..count {
                    let epoch = r.u64()?;
                    let start = r.u64()?;
                    let last = r.u64()?;
                    let lac = r.opt()?;
                    let trim = r.u64()?;
                    epochs.push((
                        epoch,
                        EpochMeta {
                            start,
                            last,
                            lac,
                            trim,
                        },
                    ));
                }
                writers.push(WriterSnapshot {
                    name,
                    meta,
                    forgot,
                    epochs,
                });
            }
            Record::Snapshot(writers)
        }
        TAG_EPOCH => Record::Epoch {
            writer: r.str()?,
            meta: r.writer()?,
        },
        TAG_ENTRY => {
            let writer = r.str()?;
            let epoch = r.u64()?;
            let ordinal = r.u64()?;
            let start = r.u64()?;
            let lac = r.opt()?;
            let trim = r.u64()?;
            let bytes = std::mem::take(&mut r.0);
            Record::Entry {
                writer,
                epoch,
                ordinal,
                start,
                lac,
                trim,
                bytes,
            }
        }
        TAG_RAISE => Record::Raise {
            writer: r.str()?,
            epoch: r.u64()?,
            lac: r.opt()?,
            trim: r.u64()?,
        },
        TAG_FORGET => {
            let writer = r.str()?;
            let through = r.u64()?;
            let kept = r.epochs()?;
            Record::Forget {
                writer,
                forgot: Forgot { through, kept },
                epochs: r.epochs()?,
            }
        }
        _ => return None,
    };
    r.0.is_empty().then_some(record)
}

fn put_u64(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}

fn put_opt(out: &mut Vec<u8>, n: Option<u64>) {
    put_u64(out, n.map_or(0, |n| n.saturating_add(1)));
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    let len = u16::try_from(s.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes().get(..usize::from(len)).unwrap_or_default());
}

fn put_epochs(out: &mut Vec<u8>, epochs: &[u64]) {
    put_u32(out, epochs.len());
    for epoch in epochs {
        put_u64(out, *epoch);
    }
}

fn put_writer(out: &mut Vec<u8>, meta: WriterMeta) {
    put_opt(out, meta.highest);
    put_opt(out, meta.floor);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn opt(&mut self) -> Option<Option<u64>> {
        let n = self.u64()?;
        Some(n.checked_sub(1))
    }

    fn str(&mut self) -> Option<&'a str> {
        let len = usize::from(self.u16()?);
        std::str::from_utf8(self.take(len)?).ok()
    }

    /// A count and that many epochs; bounded by the frame's own length.
    fn epochs(&mut self) -> Option<Vec<u64>> {
        let n = self.u32()?;
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(self.u64()?);
        }
        Some(out)
    }

    fn writer(&mut self) -> Option<WriterMeta> {
        Some(WriterMeta {
            highest: self.opt()?,
            floor: self.opt()?,
        })
    }
}

#[cfg(test)]
mod tests;
