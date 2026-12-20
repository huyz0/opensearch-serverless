//! Snapshot files ([ADR 0903] P5): the registers at an applied index, as
//! CRC frames in a file `snap-<index>`. A file is a snapshot only if it
//! ends in a valid trailer: the trailer is the commit marker, so a torn or
//! half-received file is simply ignored.
//!
//! [ADR 0903]: ../../../docs/adr/0903-the-state-role-persists-a-wal-and-snapshots.md

use std::io;
use std::sync::Arc;

use crate::disk::{Disk, DiskFile};
use crate::kv::Kv;
use crate::members::Members;

const MAGIC: &[u8; 4] = b"OSS3";
const KIND_HEADER: u8 = 10;
const KIND_BATCH: u8 = 11;
const KIND_TRAILER: u8 = 12;
const HEADER: usize = 8;
const MAX_FRAME: usize = (16 << 20) + (1 << 20);
/// Bytes of registers gathered into one frame.
pub const BATCH_BYTES: usize = 1 << 20;

/// What a snapshot file records about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    /// The last log index it covers.
    pub index: u64,
    /// The term of that entry.
    pub term: u64,
    /// The digest of everything applied up to it.
    pub digest: u64,
    /// The group's configuration as of that index.
    pub members: Members,
}

/// A snapshot read back.
#[derive(Debug)]
pub struct Loaded {
    /// What it records.
    pub meta: Meta,
    /// The registers.
    pub kv: Kv,
}

/// The file name of the snapshot covering `index`.
pub fn name(index: u64) -> String {
    format!("snap-{index:020}")
}

fn frame(kind: u8, body: &[u8], out: &mut Vec<u8>) {
    let mut inner = Vec::with_capacity(body.len().saturating_add(1));
    inner.push(kind);
    inner.extend_from_slice(body);
    out.extend_from_slice(&u32::try_from(inner.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&inner).to_le_bytes());
    out.extend_from_slice(&inner);
}

/// Bytes written between the syncs of a durable snapshot.
const SYNC_BYTES: usize = 64 << 20;

/// Writes the snapshot of `kv` at `meta` and makes it durable. A failure
/// leaves at worst a file with no trailer, which is ignored.
///
/// # Errors
/// The disk failed; the replica must stop.
pub fn write(disk: &dyn Disk, meta: Meta, kv: &Kv, sync: bool) -> io::Result<()> {
    let n = name(meta.index);
    if disk.names()?.contains(&n) {
        // A torn file an earlier attempt left.
        disk.remove(&n)?;
    }
    let file = disk.open(&n, true)?;
    let mut buf = Vec::new();
    let mut head = Vec::new();
    head.extend_from_slice(MAGIC);
    for v in [meta.index, meta.term, meta.digest] {
        head.extend_from_slice(&v.to_le_bytes());
    }
    let members = meta.members.encode();
    head.extend_from_slice(
        &u32::try_from(members.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    head.extend_from_slice(&members);
    let range = kv.range_for_snapshot().encode();
    head.extend_from_slice(&u32::try_from(range.len()).unwrap_or(u32::MAX).to_le_bytes());
    head.extend_from_slice(&range);
    frame(KIND_HEADER, &head, &mut buf);
    let (mut count, mut batch, mut batch_len) = (0u64, Vec::new(), 0usize);
    let mut unsynced = 0usize;
    for (key, generation, value) in kv.iter() {
        batch.extend_from_slice(&u32::try_from(key.len()).unwrap_or(0).to_le_bytes());
        batch.extend_from_slice(key.as_bytes());
        batch.extend_from_slice(&generation.to_le_bytes());
        batch.extend_from_slice(&u32::try_from(value.len()).unwrap_or(0).to_le_bytes());
        batch.extend_from_slice(value);
        count = count.saturating_add(1);
        batch_len = batch_len
            .saturating_add(key.len())
            .saturating_add(value.len());
        if batch_len >= BATCH_BYTES {
            frame(KIND_BATCH, &batch, &mut buf);
            file.append(&buf)?;
            unsynced = unsynced.saturating_add(buf.len());
            // A large snapshot syncs as it goes: no single sync holds
            // its whole size, so a node's stall check sees the disk move.
            if sync && unsynced >= SYNC_BYTES {
                file.sync()?;
                unsynced = 0;
            }
            buf.clear();
            batch.clear();
            batch_len = 0;
        }
    }
    if !batch.is_empty() {
        frame(KIND_BATCH, &batch, &mut buf);
    }
    frame(KIND_TRAILER, &count.to_le_bytes(), &mut buf);
    file.append(&buf)?;
    if sync {
        file.sync()?;
        disk.sync_dir()?;
    }
    Ok(())
}

/// Makes a snapshot written without a sync durable: its bytes, then its
/// directory entry.
///
/// # Errors
/// The disk failed.
pub fn make_durable(disk: &dyn Disk, index: u64) -> io::Result<()> {
    disk.open(&name(index), false)?.sync()?;
    disk.sync_dir()
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u32(&mut self) -> Option<usize> {
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        usize::try_from(u32::from_le_bytes(b)).ok()
    }
    fn u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    }
}

fn read_frame(file: &dyn DiskFile, at: &mut u64, total: u64) -> Option<(u8, Vec<u8>)> {
    let remaining = total.checked_sub(*at)?;
    if remaining < HEADER as u64 {
        return None;
    }
    let mut h = [0u8; HEADER];
    file.read_at(*at, &mut h).ok()?;
    let len = usize::try_from(u32::from_le_bytes([h[0], h[1], h[2], h[3]])).ok()?;
    let crc = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
    if len == 0 || len > MAX_FRAME || (len as u64) > remaining.saturating_sub(HEADER as u64) {
        return None;
    }
    let mut body = vec![0; len];
    file.read_at(at.saturating_add(HEADER as u64), &mut body)
        .ok()?;
    if crc32fast::hash(&body) != crc {
        return None;
    }
    *at = at.saturating_add(HEADER as u64).saturating_add(len as u64);
    let kind = *body.first()?;
    body.remove(0);
    Some((kind, body))
}

fn parse(file: &dyn DiskFile, max_bytes: usize, check_trailer: bool) -> Option<Loaded> {
    parse_shifted(file, max_bytes, check_trailer, 0)
}

/// A whole snapshot file read back with every generation raised by
/// `shift`: `None` if the file is torn, damaged, larger than `max_bytes`
/// of registers, or a raised generation would leave the signed range.
#[must_use]
pub fn load_file(file: &dyn DiskFile, max_bytes: usize, shift: u64) -> Option<Loaded> {
    parse_shifted(file, max_bytes, true, shift)
}

/// What a snapshot file's header records, and its bounds, without reading
/// its registers.
#[must_use]
pub fn read_head(file: &dyn DiskFile) -> Option<(Meta, crate::range::RangeState)> {
    let total = file.len().ok()?;
    let mut at = 0;
    let (kind, head) = read_frame(file, &mut at, total)?;
    head_of(kind, &head)
}

fn head_of(kind: u8, head: &[u8]) -> Option<(Meta, crate::range::RangeState)> {
    let mut c = Cur(head);
    if kind != KIND_HEADER || c.take(4)? != MAGIC {
        return None;
    }
    let (index, term, digest) = (c.u64()?, c.u64()?, c.u64()?);
    let members_len = c.u32()?;
    let meta = Meta {
        index,
        term,
        digest,
        members: Members::decode(c.take(members_len)?)?,
    };
    let range_len = c.u32()?;
    let range = crate::range::RangeState::decode(c.take(range_len)?)?;
    Some((meta, range))
}

fn parse_shifted(
    file: &dyn DiskFile,
    max_bytes: usize,
    check_trailer: bool,
    shift: u64,
) -> Option<Loaded> {
    let total = file.len().ok()?;
    let mut at = 0;
    let (kind, head) = read_frame(file, &mut at, total)?;
    let (meta, range) = head_of(kind, &head)?;
    let mut kv = Kv::new(max_bytes);
    kv.set_range(range);
    let mut count = 0u64;
    loop {
        let (kind, body) = match read_frame(file, &mut at, total) {
            Some(f) => f,
            None if !check_trailer => break,
            None => return None,
        };
        match kind {
            KIND_BATCH => {
                let mut c = Cur(&body);
                while !c.0.is_empty() {
                    let klen = c.u32()?;
                    let key = std::str::from_utf8(c.take(klen)?).ok()?;
                    let generation = shifted(c.u64()?, shift)?;
                    let vlen = c.u32()?;
                    let value = c.take(vlen)?;
                    if !kv.load(key, generation, value) {
                        return None;
                    }
                    count = count.saturating_add(1);
                }
            }
            KIND_TRAILER => {
                let mut c = Cur(&body);
                return (c.u64()? == count && at == total).then_some(Loaded { meta, kv });
            }
            _ => return None,
        }
    }
    Some(Loaded { meta, kv })
}

// A generation raised by `shift`, kept inside the signed 64-bit range
// registers use.
fn shifted(generation: u64, shift: u64) -> Option<u64> {
    if shift == 0 {
        return Some(generation);
    }
    generation
        .checked_add(shift)
        .filter(|g| *g < i64::MAX as u64)
}

/// The newest snapshot with a valid trailer, if any; others are ignored.
///
/// # Errors
/// The disk failed.
pub fn load_newest(disk: &dyn Disk, max_bytes: usize) -> io::Result<Option<Loaded>> {
    load_with(disk, max_bytes, true)
}

/// As [`load_newest`], optionally trusting a file with no trailer: a
/// planted fault for the simulation.
///
/// # Errors
/// The disk failed.
pub fn load_with(
    disk: &dyn Disk,
    max_bytes: usize,
    check_trailer: bool,
) -> io::Result<Option<Loaded>> {
    let mut names: Vec<String> = disk
        .names()?
        .into_iter()
        .filter(|n| n.starts_with("snap-"))
        .collect();
    names.sort();
    for n in names.iter().rev() {
        let file = disk.open(n, false)?;
        if let Some(l) = parse(file.as_ref(), max_bytes, check_trailer) {
            return Ok(Some(l));
        }
    }
    Ok(None)
}

/// Reads up to `max` bytes of the snapshot `index` from `offset`: the
/// bytes and whether they end the file.
///
/// # Errors
/// The file is missing or the disk failed.
pub fn read_chunk(
    disk: &dyn Disk,
    index: u64,
    offset: u64,
    max: usize,
) -> io::Result<(Vec<u8>, bool)> {
    let file = disk.open(&name(index), false)?;
    let total = file.len()?;
    let want = usize::try_from(total.saturating_sub(offset))
        .unwrap_or(usize::MAX)
        .min(max);
    let mut buf = vec![0; want];
    file.read_at(offset, &mut buf)?;
    Ok((buf, offset.saturating_add(want as u64) >= total))
}

/// Writes a received piece: offset 0 starts the file afresh, any other
/// offset must continue it. The piece is synced before this returns.
///
/// # Errors
/// The disk failed, or the piece does not continue the file.
pub fn write_chunk(disk: &dyn Disk, index: u64, offset: u64, data: &[u8]) -> io::Result<()> {
    let n = name(index);
    let file = if offset == 0 {
        if disk.names()?.contains(&n) {
            disk.remove(&n)?;
        }
        disk.open(&n, true)?
    } else {
        disk.open(&n, false)?
    };
    if file.len()? != offset {
        return Err(io::Error::other(
            "a snapshot piece does not continue the file",
        ));
    }
    file.append(data)?;
    file.sync()
}

/// Makes a received snapshot's directory entry durable and loads it.
///
/// # Errors
/// The disk failed.
pub fn finish(disk: &dyn Disk, index: u64, max_bytes: usize) -> io::Result<Option<Loaded>> {
    disk.sync_dir()?;
    let file: Arc<dyn DiskFile> = disk.open(&name(index), false)?;
    Ok(parse(file.as_ref(), max_bytes, true))
}

/// Removes every snapshot older than `keep`.
///
/// # Errors
/// The disk failed.
pub fn prune(disk: &dyn Disk, keep: u64) -> io::Result<()> {
    for n in disk.names()? {
        if n.starts_with("snap-") && n.as_str() < name(keep).as_str() {
            disk.remove(&n)?;
        }
    }
    Ok(())
}
