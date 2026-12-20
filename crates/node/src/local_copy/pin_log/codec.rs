//! The pin log's frames and payloads: a frame is the payload's length and
//! CRC-32, each a little-endian `u32`, then the payload, a tag byte and
//! its fields in little-endian order. A log this build starts begins
//! with a [`TAG_SHARD_V2`] frame: a magic, the format's version and the
//! shard's mode (docs/specs/ebs-accept, EA-vi design P). Logs an older
//! build wrote start with [`TAG_SHARD`] or [`TAG_SHARD_NAMED`] and read as
//! shards kept in hybrid mode.
//!
//! A later format keeps three things so this build stops on it rather
//! than removing it: the frame (length and CRC-32 before the payload), the
//! first frame's tag [`TAG_SHARD_V2`], and the magic and version byte
//! right after it. Anything else in a first frame reads as no log of this
//! node's and is removed.

use std::io::{self, ErrorKind, Read};
use std::sync::Arc;

use oss_cluster::pins::{CommitKey, Files};

use super::Op;
use crate::local_copy::named::Run;

/// The largest payload a frame may carry: a request's 256 files with keys
/// of 1,024 bytes fit, and so do a restore frame's 256 runs.
pub(super) const MAX_FRAME: usize = 512 << 10;

const TAG_SHARD: u8 = 1;
const TAG_APPLY: u8 = 2;
const TAG_RELEASE: u8 = 3;
const TAG_RESTORE: u8 = 4;
const TAG_SHARD_NAMED: u8 = 5;
const TAG_SHARD_V2: u8 = 6;
const TAG_CLAIMED: u8 = 7;

/// Opens a [`TAG_SHARD_V2`] frame's fields.
const MAGIC: &[u8; 4] = b"OSPL";

/// The log format this build writes; a later one is never read. 3 adds
/// claims (docs/specs/metadata-on-state AC-51), which a build reading only
/// 2 would take for damage: it refuses the log as a later format instead.
pub(super) const VERSION: u8 = 3;

/// The oldest format of a shard frame this build reads: 2 is 3 without
/// claims.
const OLDEST: u8 = 2;

/// Appends one frame whose payload `write` puts in.
///
/// # Errors
///
/// The payload passes [`MAX_FRAME`] or holds a string past `u16::MAX`
/// bytes: nothing is appended, since replay would stop there.
pub(super) fn frame(out: &mut Vec<u8>, write: impl FnOnce(&mut Vec<u8>) -> bool) -> io::Result<()> {
    let start = out.len();
    out.extend_from_slice(&[0; 8]);
    let fits = write(out);
    let payload = out.get(start.saturating_add(8)..).unwrap_or_default();
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|&l| l as usize <= MAX_FRAME);
    let Some(len) = len.filter(|_| fits) else {
        out.truncate(start);
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "a pin log frame past its bounds",
        ));
    };
    let crc = crc32fast::hash(payload);
    if let Some(head) = out.get_mut(start..start.saturating_add(8)) {
        head[..4].copy_from_slice(&len.to_le_bytes());
        head[4..].copy_from_slice(&crc.to_le_bytes());
    }
    Ok(())
}

/// Reads the next frame's payload into `payload`; its length on disk, or
/// `None` at the end or at a frame that is short, too large or does not
/// check.
pub(super) fn read_frame(reader: &mut impl Read, payload: &mut Vec<u8>) -> io::Result<Option<u64>> {
    let mut head = [0u8; 8];
    if !read_full(reader, &mut head)? {
        return Ok(None);
    }
    let [l0, l1, l2, l3, c0, c1, c2, c3] = head;
    let len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if len > MAX_FRAME {
        return Ok(None);
    }
    payload.clear();
    payload.resize(len, 0);
    if !read_full(reader, payload)?
        || crc32fast::hash(payload) != u32::from_le_bytes([c0, c1, c2, c3])
    {
        return Ok(None);
    }
    Ok(Some(len.saturating_add(8) as u64))
}

/// Fills `buf`; `false` when the input ends first.
fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// Writes the shard frame's payload: the magic, [`VERSION`], whether the
/// shard's index keeps its files on node disks, the shard, and its index
/// name when known; `false` if a name is too long.
pub(super) fn shard_payload(
    out: &mut Vec<u8>,
    shard: &str,
    index: Option<&str>,
    on_disks: bool,
) -> bool {
    out.push(TAG_SHARD_V2);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.push(u8::from(on_disks));
    if !put_str(out, shard) {
        return false;
    }
    match index {
        None => {
            out.push(0);
            true
        }
        Some(index) => {
            out.push(1);
            put_str(out, index)
        }
    }
}

/// The shard frame of a log written by an older build: a test writes one.
#[cfg(test)]
pub(super) fn shard_payload_v1(out: &mut Vec<u8>, shard: &str, index: Option<&str>) -> bool {
    match index {
        None => {
            out.push(TAG_SHARD);
            put_str(out, shard)
        }
        Some(index) => {
            out.push(TAG_SHARD_NAMED);
            put_str(out, shard) && put_str(out, index)
        }
    }
}

/// Writes `op`'s payload; `false` if a key is too long.
pub(super) fn op_payload(out: &mut Vec<u8>, op: &Op<Run>) -> bool {
    match op {
        Op::Apply(key, files, runs) => {
            out.push(TAG_APPLY);
            put_key(out, *key);
            match files {
                Files::Whole => out.push(0),
                Files::Over(base) => {
                    out.push(1);
                    put_key(out, *base);
                }
                Files::Claim(None) => out.push(2),
                Files::Claim(Some(base)) => {
                    out.push(3);
                    put_key(out, *base);
                }
            }
            put_runs(out, runs)
        }
        Op::Release(generation) => {
            out.push(TAG_RELEASE);
            out.extend_from_slice(&generation.to_le_bytes());
            true
        }
        Op::Restore(key, runs) => {
            out.push(TAG_RESTORE);
            put_key(out, *key);
            put_runs(out, runs)
        }
        Op::Claimed(key) => {
            out.push(TAG_CLAIMED);
            put_key(out, *key);
            true
        }
    }
}

fn put_key(out: &mut Vec<u8>, key: CommitKey) {
    out.extend_from_slice(&key.term.to_le_bytes());
    out.extend_from_slice(&key.generation.to_le_bytes());
}

/// Writes `s` with its length; `false`, writing nothing, past `u16::MAX`.
fn put_str(out: &mut Vec<u8>, s: &str) -> bool {
    let Ok(len) = u16::try_from(s.len()) else {
        return false;
    };
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    true
}

fn put_runs(out: &mut Vec<u8>, runs: &[Run]) -> bool {
    let Ok(count) = u32::try_from(runs.len()) else {
        return false;
    };
    out.extend_from_slice(&count.to_le_bytes());
    for (key, offset, len) in runs {
        if !put_str(out, key) {
            return false;
        }
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    true
}

/// A decoded frame.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Parsed {
    /// The shard, its index name when the log knows it, and whether its
    /// index keeps its files on node disks.
    Shard(String, Option<String>, bool),
    /// A shard frame of a later format than [`VERSION`]: never read, and
    /// never removed.
    Later(u8),
    Op(Op<Run>),
}

/// Decodes one payload, keys made by `intern`; `None` if it does not
/// decode whole.
pub(super) fn parse(payload: &[u8], intern: &mut dyn FnMut(&str) -> Arc<str>) -> Option<Parsed> {
    let mut at = Cursor(payload);
    let parsed = match at.u8()? {
        TAG_SHARD => Parsed::Shard(at.str()?.to_owned(), None, false),
        TAG_SHARD_NAMED => {
            let shard = at.str()?.to_owned();
            Parsed::Shard(shard, Some(at.str()?.to_owned()), false)
        }
        TAG_SHARD_V2 => {
            if at.take(MAGIC.len())? != MAGIC {
                return None;
            }
            let version = at.u8()?;
            if version > VERSION {
                return Some(Parsed::Later(version));
            }
            if version < OLDEST {
                return None;
            }
            let on_disks = match at.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let shard = at.str()?.to_owned();
            let index = match at.u8()? {
                0 => None,
                1 => Some(at.str()?.to_owned()),
                _ => return None,
            };
            Parsed::Shard(shard, index, on_disks)
        }
        TAG_APPLY => {
            let key = at.key()?;
            let files = match at.u8()? {
                0 => Files::Whole,
                1 => Files::Over(at.key()?),
                2 => Files::Claim(None),
                3 => Files::Claim(Some(at.key()?)),
                _ => return None,
            };
            Parsed::Op(Op::Apply(key, files, at.runs(intern)?))
        }
        TAG_RELEASE => Parsed::Op(Op::Release(at.u64()?)),
        TAG_RESTORE => {
            let key = at.key()?;
            Parsed::Op(Op::Restore(key, at.runs(intern)?))
        }
        TAG_CLAIMED => Parsed::Op(Op::Claimed(at.key()?)),
        _ => return None,
    };
    at.0.is_empty().then_some(parsed)
}

/// The payload's bytes not yet decoded.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn key(&mut self) -> Option<CommitKey> {
        let term = self.u64()?;
        let generation = self.u64()?;
        Some(CommitKey { term, generation })
    }

    fn str(&mut self) -> Option<&'a str> {
        let len = u16::from_le_bytes(self.take(2)?.try_into().ok()?);
        std::str::from_utf8(self.take(usize::from(len))?).ok()
    }

    fn runs(&mut self, intern: &mut dyn FnMut(&str) -> Arc<str>) -> Option<Vec<Run>> {
        let count = u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize;
        // ALLOC: one run a decoded entry, bounded by the frame's bytes (each
        // run takes at least 18 of them).
        let mut runs = Vec::with_capacity(count.min(self.0.len() / 18));
        for _ in 0..count {
            let key = intern(self.str()?);
            runs.push((key, self.u64()?, self.u64()?));
        }
        Some(runs)
    }
}
