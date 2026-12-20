//! Reading a log back after a restart.

use crate::disk::{Disk, DiskFile};
use crate::raft::{Entry, HardState};
use crate::wal::WalError;
use crate::wal::codec::{HEADER, MAX_FRAME, Record, decode, header};

/// What a log held.
#[derive(Debug, Default)]
pub struct Recovered {
    /// The latest hard state.
    pub hard: HardState,
    /// The index before the first entry kept (0 for a log from the start).
    pub base: u64,
    /// The entries, from index `base + 1`.
    pub log: Vec<Entry>,
    /// Segments before the last, oldest first, with the log's last index
    /// when each ended.
    pub(super) sealed: Vec<(String, u64)>,
    // Whether the last segment opens with a start record (or is the first).
    pub(super) anchored: bool,
    starts: u64,
    // Whether the next record is the oldest segment's first.
    opening: bool,
    // Whether `base` came from a segment's start, not a snapshot.
    soft: bool,
    pub(super) last_segment: Option<(String, u64, u64)>,
}

fn read_exact(file: &dyn DiskFile, at: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0; len];
    file.read_at(at, &mut buf).ok()?;
    Some(buf)
}

// Applies `record` to the recovered state; false if it does not follow.
fn apply(state: &mut Recovered, record: Record) -> bool {
    match record {
        Record::Hard(h) => {
            if h.term < state.hard.term
                || (h.term == state.hard.term
                    && state.hard.vote.is_some()
                    && h.vote != state.hard.vote)
            {
                return false;
            }
            state.hard = h;
        }
        Record::Truncate(from) => {
            if from == 0 {
                return false;
            }
            if from <= state.base {
                // Only a start taken from an older segment's end may sit
                // above a cut: that segment was deleted once a snapshot
                // covered the entries that replaced the cut ones.
                if !state.soft {
                    return false;
                }
                state.log.clear();
                state.base = from.saturating_sub(1);
            }
            let keep =
                usize::try_from(from.saturating_sub(1).saturating_sub(state.base)).unwrap_or(0);
            state.log.truncate(keep);
            state.opening = false;
        }
        Record::Start(at) => {
            state.starts = state.starts.saturating_add(1);
            if state.opening {
                // The oldest segment left: the log begins after it.
                state.base = at;
                state.soft = true;
                state.opening = false;
            } else if at != state.last() {
                return false;
            }
        }
        Record::Rebase(at) => {
            state.log.clear();
            state.base = at;
            state.soft = false;
            state.opening = false;
        }
        Record::Entry(e) => {
            state.opening = false;
            if e.index != state.last().saturating_add(1) {
                return false;
            }
            state.log.push(e);
        }
    }
    true
}

impl Recovered {
    fn last(&self) -> u64 {
        self.base
            .saturating_add(u64::try_from(self.log.len()).unwrap_or(u64::MAX))
    }
}

// Whether a whole, CRC-correct frame starts at `at`.
fn frame_at(file: &dyn DiskFile, at: u64, total: u64) -> bool {
    let remaining = total.saturating_sub(at);
    if remaining < HEADER as u64 {
        return false;
    }
    let Some(head) = read_exact(file, at, HEADER) else {
        return false;
    };
    let mut h = [0u8; HEADER];
    h.copy_from_slice(&head);
    let (len, crc) = header(&h);
    if len == 0 || len > MAX_FRAME || (len as u64) > remaining.saturating_sub(HEADER as u64) {
        return false;
    }
    read_exact(file, at.saturating_add(HEADER as u64), len)
        .is_some_and(|b| crc32fast::hash(&b) == crc)
}

/// Where a segment's good frames end, or `None` if every byte is good.
fn scan(file: &dyn DiskFile, state: &mut Recovered) -> Result<Option<u64>, WalError> {
    let total = file.len()?;
    let mut at = 0u64;
    while at < total {
        let remaining = total.saturating_sub(at);
        let bad = Ok(Some(at));
        let Some(head) = read_exact(file, at, HEADER).filter(|_| remaining >= HEADER as u64) else {
            return bad;
        };
        let mut h = [0u8; HEADER];
        h.copy_from_slice(&head);
        let (len, crc) = header(&h);
        if len == 0 || len > MAX_FRAME || (len as u64) > remaining.saturating_sub(HEADER as u64) {
            return bad;
        }
        let Some(body) = read_exact(file, at.saturating_add(HEADER as u64), len) else {
            return bad;
        };
        if crc32fast::hash(&body) != crc {
            // A bad frame with a good one right after it is a damaged
            // sector, not a torn tail: acked frames follow, so refuse.
            let after = at.saturating_add(HEADER as u64).saturating_add(len as u64);
            if frame_at(file, after, total) {
                return Err(WalError::Corrupt("a bad frame before good ones"));
            }
            return bad;
        }
        let Some(record) = decode(&body) else {
            return bad;
        };
        if !apply(state, record) {
            return Err(WalError::Corrupt(
                "a record does not follow the ones before",
            ));
        }
        at = at.saturating_add(HEADER as u64).saturating_add(len as u64);
    }
    Ok(None)
}

pub(super) fn recover(disk: &dyn Disk) -> Result<Recovered, WalError> {
    let mut names: Vec<String> = disk
        .names()?
        .into_iter()
        .filter(|n| n.starts_with("wal-"))
        .collect();
    names.sort();
    let mut state = Recovered {
        opening: true,
        anchored: true,
        ..Recovered::default()
    };
    let count = names.len();
    for (i, name) in names.into_iter().enumerate() {
        let file = disk.open(&name, false)?;
        let last = i.saturating_add(1) == count;
        let starts = state.starts;
        let cut = scan(file.as_ref(), &mut state)?;
        if let Some(at) = cut {
            if !last {
                return Err(WalError::Corrupt("a bad frame before the log's end"));
            }
            file.truncate(at)?;
            file.sync()?;
        }
        if !last {
            let end = state.last();
            state.sealed.push((name.clone(), end));
        }
        if last {
            let segment = name
                .trim_start_matches("wal-")
                .parse::<u64>()
                .map_err(|_| WalError::Corrupt("a segment with a bad name"))?;
            state.anchored = segment == 1 || state.starts > starts;
            state.last_segment = Some((name, file.len()?, segment));
        }
    }
    Ok(state)
}
