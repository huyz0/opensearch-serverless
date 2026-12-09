//! Opening a journal: the incarnation, every segment replayed into a
//! [`State`], the newest segment's torn tail cut, every file synced, and a
//! fresh segment started, before anything is answered.
//!
//! A new journal writes its first segment, durably, before its
//! incarnation file; so an incarnation file without any segment means a
//! lost journal, never an unfinished start, and refuses to open.

use std::collections::{BTreeMap, HashMap};

use crate::codec::{self, FRAME_HEAD, MAX_RECORD, Record};
use crate::disk::{Disk, DiskFile};
use crate::error::OpenError;
use crate::journal::{Journal, segment_name, segment_seq};
use crate::state::{Loc, State};

/// The incarnation file's name.
pub(crate) const INCARNATION: &str = "incarnation";

/// An opened journal, its replayed state and the open's lock guard.
pub(crate) struct Opened {
    pub journal: Journal,
    pub state: State,
    pub guard: Box<dyn Send + Sync>,
}

/// Opens the journal in `disk`.
pub(crate) fn open(disk: Box<dyn Disk>, segment_bytes: u64) -> Result<Opened, OpenError> {
    let guard = disk.lock()?.ok_or(OpenError::Locked)?;
    let names = disk.names()?;
    let mut seqs: Vec<u64> = names.iter().filter_map(|n| segment_seq(n)).collect();
    seqs.sort_unstable();
    let has_id = names.iter().any(|n| n == INCARNATION);
    if !has_id {
        if !unfinished_start(&*disk, &seqs)? {
            return Err(OpenError::Incarnation);
        }
        for &seq in &seqs {
            disk.remove(&segment_name(seq))?;
        }
        return start(disk, guard, segment_bytes);
    }
    if seqs.is_empty() {
        return Err(OpenError::Incarnation);
    }
    let Some(incarnation) = read_incarnation(&*disk)? else {
        // The id file's name is durable but its bytes are not: an
        // unfinished start, if the only segment holds nothing.
        if !unfinished_start(&*disk, &seqs)? {
            return Err(OpenError::Incarnation);
        }
        disk.remove(INCARNATION)?;
        for &seq in &seqs {
            disk.remove(&segment_name(seq))?;
        }
        disk.sync_dir()?;
        return start(disk, guard, segment_bytes);
    };
    let mut state = State::default();
    let mut segs = BTreeMap::new();
    let mut total = 0u64;
    let newest = seqs.last().copied().unwrap_or(0);
    for &seq in &seqs {
        let file = disk.open(&segment_name(seq), false)?;
        let replayed = replay_segment(&*file, seq, incarnation, &mut state)?;
        let len = file.len()?;
        if replayed.good < len {
            if seq != newest || replayed.good_after {
                return Err(OpenError::Corrupt(format!(
                    "segment {seq}: a bad frame before good ones"
                )));
            }
            file.truncate(replayed.good)?;
        }
        if !replayed.headed {
            if seq != newest || seqs.len() == 1 {
                return Err(OpenError::Corrupt(format!("segment {seq} has no header")));
            }
            disk.remove(&segment_name(seq))?;
            continue;
        }
        file.sync()?;
        total = total.saturating_add(replayed.good);
        segs.insert(seq, file);
    }
    disk.sync_dir()?;
    if let Some((writer, epoch, ordinal)) = state.first_hole() {
        return Err(OpenError::Corrupt(format!(
            "{writer} epoch {epoch} lacks ordinal {ordinal}"
        )));
    }
    let current = segs.keys().last().copied().unwrap_or(0);
    let mut journal = Journal {
        disk,
        incarnation,
        segs,
        current,
        end: 0,
        total,
        staged: Vec::new(),
        pins: HashMap::new(),
        segment_bytes,
    };
    journal.roll(&state)?;
    journal.delete_dead(&state)?;
    Ok(Opened {
        journal,
        state,
        guard,
    })
}

/// Whether segments without an incarnation file are a start that never
/// finished: none, or one segment holding only its header and an empty
/// snapshot. Nothing was answered from such a journal.
fn unfinished_start(disk: &dyn Disk, seqs: &[u64]) -> Result<bool, OpenError> {
    match seqs {
        [] => Ok(true),
        [seq] => {
            let file = disk.open(&segment_name(*seq), false)?;
            let mut scratch = State::default();
            let replayed = replay_segment(&*file, *seq, None, &mut scratch);
            Ok(replayed.is_ok_and(|r| !r.good_after && r.records <= 2)
                && scratch.writers.is_empty())
        }
        _ => Ok(false),
    }
}

/// Starts a new journal: its first segment, then its incarnation file.
fn start(
    disk: Box<dyn Disk>,
    guard: Box<dyn Send + Sync>,
    segment_bytes: u64,
) -> Result<Opened, OpenError> {
    let mut incarnation = [0u8; 16];
    getrandom::fill(&mut incarnation)
        .map_err(|e| OpenError::Io(std::io::Error::other(e.to_string())))?;
    let state = State::default();
    let mut journal = Journal {
        disk,
        incarnation,
        segs: BTreeMap::new(),
        current: 0,
        end: 0,
        total: 0,
        staged: Vec::new(),
        pins: HashMap::new(),
        segment_bytes,
    };
    journal.roll(&state)?;
    let file = journal.disk.open(INCARNATION, true)?;
    file.append(&incarnation)?;
    file.sync()?;
    journal.disk.sync_dir()?;
    Ok(Opened {
        journal,
        state,
        guard,
    })
}

/// The incarnation id; `None` if the file is short (its bytes never
/// became durable); refused if it is longer.
fn read_incarnation(disk: &dyn Disk) -> Result<Option<[u8; 16]>, OpenError> {
    let file = disk.open(INCARNATION, false)?;
    match file.len()? {
        16 => {
            let mut id = [0u8; 16];
            file.read_at(0, &mut id)?;
            Ok(Some(id))
        }
        n if n < 16 => Ok(None),
        _ => Err(OpenError::Incarnation),
    }
}

/// What replaying one segment found.
struct Replayed {
    /// Bytes of good frames from the start.
    good: u64,
    /// Whether a good frame follows the first bad one.
    good_after: bool,
    /// Whether the segment began with its header.
    headed: bool,
    /// Good records replayed.
    records: usize,
}

/// Replays one segment's records into `state`. With `incarnation` set, a
/// header naming another one, or another sequence number, refuses.
fn replay_segment(
    file: &dyn DiskFile,
    seq: u64,
    incarnation: impl Into<Option<[u8; 16]>>,
    state: &mut State,
) -> Result<Replayed, OpenError> {
    let incarnation = incarnation.into();
    let len = file.len()?;
    let mut at = 0u64;
    let mut records = 0usize;
    let mut headed = false;
    let mut payload = Vec::new();
    while let Some(next) = frame_at(file, at, len, &mut payload)? {
        let Some(record) = codec::decode(&payload) else {
            break;
        };
        match record {
            Record::Header {
                incarnation: id,
                seq: s,
            } => {
                if records != 0 || s != seq || incarnation.is_some_and(|want| want != id) {
                    return Err(OpenError::Incarnation);
                }
                headed = true;
            }
            _ if !headed => break,
            Record::Snapshot(writers) => {
                for w in &writers {
                    state.snapshot_writer(w);
                }
            }
            Record::Epoch { writer, meta } => state.set_writer(writer, meta),
            Record::Entry {
                writer,
                epoch,
                ordinal,
                start,
                lac,
                trim,
                bytes,
            } => {
                let loc = Loc {
                    seg: seq,
                    offset: u32::try_from(at.saturating_add(codec::entry_prefix(writer) as u64))
                        .unwrap_or(u32::MAX),
                    len: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
                    crc: crc32fast::hash(bytes),
                };
                state.hold(writer, epoch, ordinal, start, lac, trim, loc);
            }
            Record::Raise {
                writer,
                epoch,
                lac,
                trim,
            } => state.raise(writer, epoch, lac, trim),
            Record::Forget {
                writer,
                forgot,
                epochs,
            } => state.forget(writer, Some(forgot), &epochs),
        }
        records = records.saturating_add(1);
        at = next;
    }
    let good_after = at < len && good_frame_after(file, at, len)?;
    Ok(Replayed {
        good: at,
        good_after,
        headed,
        records,
    })
}

/// Reads the frame at `at` into `payload`; the offset after it, or `None`
/// if it is short, too large or does not check.
fn frame_at(
    file: &dyn DiskFile,
    at: u64,
    len: u64,
    payload: &mut Vec<u8>,
) -> Result<Option<u64>, OpenError> {
    let rest = len.saturating_sub(at);
    if rest < FRAME_HEAD as u64 {
        return Ok(None);
    }
    let mut head = [0u8; FRAME_HEAD];
    file.read_at(at, &mut head)?;
    let (n, crc) = codec::head(&head);
    if n > MAX_RECORD || (n as u64) > rest.saturating_sub(FRAME_HEAD as u64) {
        return Ok(None);
    }
    payload.clear();
    payload.resize(n, 0);
    file.read_at(at.saturating_add(FRAME_HEAD as u64), payload)?;
    if crc32fast::hash(payload) != crc {
        return Ok(None);
    }
    Ok(Some(
        at.saturating_add(FRAME_HEAD as u64)
            .saturating_add(n as u64),
    ))
}

/// Where the frame at `at` would end by its declared length, if that
/// length is plausible and within the file.
fn declared_end(file: &dyn DiskFile, at: u64, len: u64) -> Result<Option<u64>, OpenError> {
    let rest = len.saturating_sub(at);
    if rest < FRAME_HEAD as u64 {
        return Ok(None);
    }
    let mut head = [0u8; FRAME_HEAD];
    file.read_at(at, &mut head)?;
    let (n, _) = codec::head(&head);
    if n > MAX_RECORD || (n as u64) > rest.saturating_sub(FRAME_HEAD as u64) {
        return Ok(None);
    }
    Ok(Some(
        at.saturating_add(FRAME_HEAD as u64)
            .saturating_add(n as u64),
    ))
}

/// Whether a good frame follows the bad one at `bad`, walking frame by
/// frame by declared lengths. A bad frame whose length runs past the end,
/// or is implausible, is a torn write: nothing after it is looked at.
/// Walking by frames, never byte by byte, keeps entry bytes (which
/// clients choose) from passing for frames, and costs one read a frame.
fn good_frame_after(file: &dyn DiskFile, bad: u64, len: u64) -> Result<bool, OpenError> {
    let mut payload = Vec::new();
    let Some(mut at) = declared_end(file, bad, len)? else {
        return Ok(false);
    };
    while at < len {
        if frame_at(file, at, len, &mut payload)?.is_some() && codec::decode(&payload).is_some() {
            return Ok(true);
        }
        let Some(next) = declared_end(file, at, len)? else {
            return Ok(false);
        };
        at = next;
    }
    Ok(false)
}
