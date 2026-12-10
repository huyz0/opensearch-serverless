//! The replica's decisions: what each request may change, decided from
//! [`State`] alone. A refusal changes nothing; an accepted request says
//! which records to write, and the caller applies them only once staged.

use crate::codec::{MAX_FRAME, MAX_WRITER_NAME};
use crate::error::Refusal;
use crate::state::{Forgot, Loc, State, WriterMeta};

/// Writers a replica takes appends from.
pub const MAX_WRITERS: usize = 1024;
/// Extra writers a replica takes seals for past [`MAX_WRITERS`], so a
/// takeover can always fence.
pub const SEAL_ROOM: usize = 1024;
/// Live epochs a writer may have at this replica.
pub const MAX_EPOCHS: usize = 64;
/// Epochs a forget may name as still listed: the register's own bound.
pub const MAX_LISTED: usize = 64;
/// Live entries a replica indexes, across every writer.
pub const MAX_ENTRIES: usize = 1 << 20;
/// The most bytes one read returns, each entry counted with
/// [`READ_ENTRY_OVERHEAD`] (past its first entry, which is at most
/// [`MAX_FRAME`] alone).
pub const MAX_READ_BYTES: usize = MAX_FRAME;
/// The most entries one read returns.
pub const MAX_READ_ENTRIES: usize = 4096;
/// Bytes a read counts for each entry beside its frame: what the wire
/// spends on its ordinal and length.
pub const READ_ENTRY_OVERHEAD: usize = 16;
/// The largest epoch, ordinal or start taken: what the wire carries as a
/// signed 64-bit number.
pub const MAX_NUMBER: u64 = i64::MAX as u64;

// A snapshot of every writer fits one journal record.
const _: () = assert!(
    (MAX_WRITERS + SEAL_ROOM)
        * (2 + MAX_WRITER_NAME + 24 + 4 + MAX_LISTED * 8 + 4 + MAX_EPOCHS * 40)
        + 5
        <= crate::codec::MAX_RECORD
);

/// An append or a recover, as decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Put {
    /// Hold a new entry.
    Hold,
    /// The ordinal is held: the answer is success only if its bytes are
    /// the request's.
    Held(Loc),
    /// Nothing to hold: below the run's base.
    Below,
}

/// An accepted append or recover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PutPlan {
    pub put: Put,
    /// The writer's new metadata, when the epoch raised its highest.
    pub writer: Option<WriterMeta>,
    /// Whether `lac` or trim rise without a new entry.
    pub raise: bool,
}

/// What an append or recover carries, beside the bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PutReq<'a> {
    pub writer: &'a str,
    pub epoch: u64,
    pub start: u64,
    pub ordinal: u64,
    pub lac: Option<u64>,
    pub trim: u64,
    pub len: usize,
    /// A recover: allowed on a sealed epoch only, and raises nothing.
    pub recover: bool,
}

/// What a seal answers, beside the incarnation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SealPlan {
    pub writer: Option<WriterMeta>,
    pub last: Option<u64>,
    pub lac: Option<u64>,
    pub start: Option<u64>,
    pub trim: u64,
}

/// Why a read stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadEnd {
    /// Every entry up to `to` was returned.
    Done,
    /// The replica holds no entry at this ordinal (past its last).
    Lacks(u64),
    /// `max_bytes` was reached; read on from this ordinal.
    More(u64),
}

fn entry_bound(state: &State) -> usize {
    if state.max_entries == 0 {
        MAX_ENTRIES
    } else {
        state.max_entries
    }
}

/// Writers that have appended (seal-only writers do not count): those
/// holding epochs, and those whose epochs were forgotten, whose fencing
/// state is kept for good.
fn appenders(state: &State) -> usize {
    state
        .writers
        .values()
        .filter(|w| !w.epochs.is_empty() || w.forgot.is_some())
        .count()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_WRITER_NAME
}

fn fenced(meta: WriterMeta, epoch: u64) -> bool {
    meta.highest.is_some_and(|h| epoch < h) || meta.floor.is_some_and(|f| epoch <= f)
}

fn sealed(meta: WriterMeta, epoch: u64) -> bool {
    meta.floor.is_some_and(|f| epoch <= f)
}

/// Decides an append or a recover.
pub(crate) fn put(state: &State, r: &PutReq<'_>) -> Result<PutPlan, Refusal> {
    if r.len > MAX_FRAME {
        return Err(Refusal::TooLarge);
    }
    if !valid_name(r.writer)
        || r.epoch > MAX_NUMBER
        || r.ordinal > MAX_NUMBER
        || r.start > MAX_NUMBER
    {
        return Err(Refusal::Invalid);
    }
    if !r.recover
        && (r.lac.is_some_and(|l| l >= r.ordinal)
            || r.trim > r.lac.map_or(0, |l| l.saturating_add(1)))
    {
        return Err(Refusal::Invalid);
    }
    let w = state.writer(r.writer);
    let meta = w.map(|w| w.meta).unwrap_or_default();
    // An epoch the writer's register dropped is never held again.
    if w.is_some_and(|w| {
        !w.epochs.contains_key(&r.epoch) && w.forgot.as_ref().is_some_and(|f| f.dropped(r.epoch))
    }) {
        return Err(Refusal::Fenced {
            floor: meta.floor,
            highest: meta.highest,
        });
    }
    if r.recover {
        if !sealed(meta, r.epoch) {
            return Err(Refusal::NotSealed);
        }
    } else {
        if fenced(meta, r.epoch) {
            return Err(Refusal::Fenced {
                floor: meta.floor,
                highest: meta.highest,
            });
        }
        if w.is_none_or(|w| w.epochs.is_empty() && w.forgot.is_none())
            && appenders(state) >= MAX_WRITERS
        {
            return Err(Refusal::Full);
        }
    }
    let raised = (!r.recover && meta.highest.is_none_or(|h| r.epoch > h)).then_some(WriterMeta {
        highest: Some(r.epoch),
        floor: meta.floor,
    });
    let epoch = w.and_then(|w| w.epochs.get(&r.epoch));
    let Some(e) = epoch else {
        if r.ordinal != r.start {
            return Err(Refusal::Gap { last: None });
        }
        if state.epochs_of(r.writer) >= MAX_EPOCHS || state.entries >= entry_bound(state) {
            return Err(Refusal::Full);
        }
        return Ok(PutPlan {
            put: Put::Hold,
            writer: raised,
            raise: false,
        });
    };
    let raise = !r.recover && (r.lac > e.meta.lac || r.trim > e.meta.trim);
    if r.recover && r.ordinal < e.meta.trim {
        return Err(Refusal::Trimmed { trim: e.meta.trim });
    }
    let put = if r.ordinal < e.meta.trim {
        Put::Below
    } else if r.ordinal < e.meta.start {
        return Err(Refusal::BelowStart {
            start: e.meta.start,
        });
    } else if r.ordinal <= e.meta.last {
        match e.loc(r.ordinal) {
            Some(loc) => Put::Held(loc),
            None => {
                return Err(Refusal::Gap {
                    last: Some(e.meta.last),
                });
            }
        }
    } else if r.ordinal == e.meta.last.saturating_add(1) {
        if state.entries >= entry_bound(state) {
            return Err(Refusal::Full);
        }
        Put::Hold
    } else if r.recover && r.trim == r.ordinal && r.ordinal > e.meta.trim {
        // A recover run that starts at the source's trim: everything below
        // it is published, so the gap is trimmed rather than missing.
        if state.entries >= entry_bound(state) {
            return Err(Refusal::Full);
        }
        Put::Hold
    } else {
        return Err(Refusal::Gap {
            last: Some(e.meta.last),
        });
    };
    Ok(PutPlan {
        put,
        writer: raised,
        raise: raise && put != Put::Hold,
    })
}

/// Decides a seal of `epoch`.
pub(crate) fn seal(state: &State, writer: &str, epoch: u64) -> Result<SealPlan, Refusal> {
    if !valid_name(writer) || epoch > MAX_NUMBER {
        return Err(Refusal::Invalid);
    }
    let w = state.writer(writer);
    if w.is_none() && state.writers.len() >= MAX_WRITERS.saturating_add(SEAL_ROOM) {
        return Err(Refusal::Full);
    }
    let meta = w.map(|w| w.meta).unwrap_or_default();
    let moved = meta.floor.is_none_or(|f| epoch > f);
    let e = w.and_then(|w| w.epochs.get(&epoch));
    Ok(SealPlan {
        writer: moved.then_some(WriterMeta {
            highest: meta.highest,
            floor: Some(epoch),
        }),
        last: e.map(|e| e.meta.last.max(e.meta.trim.saturating_sub(1))),
        lac: e.and_then(|e| e.meta.lac),
        start: e.map(|e| e.meta.start),
        trim: e.map_or(0, |e| e.meta.trim),
    })
}

/// A forget, as decided: the epochs to drop and what the writer's
/// register no longer lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForgetPlan {
    pub epochs: Vec<u64>,
    pub forgot: Forgot,
}

/// Decides a forget from a register read: `floor` is the register's
/// floor (the highest epoch number ever opened) and `listed` the epochs
/// it lists. Every held epoch at or below the floor that is not listed is
/// dropped, and every other one at or below it is refused from then on.
/// `None` for a writer unknown here, when nothing would change, or when
/// the read is older than the last forget's (its floor is lower).
pub(crate) fn forget(
    state: &State,
    writer: &str,
    floor: u64,
    listed: &[u64],
) -> Result<Option<ForgetPlan>, Refusal> {
    if !valid_name(writer) || floor > MAX_NUMBER || listed.len() > MAX_LISTED {
        return Err(Refusal::Invalid);
    }
    let Some(w) = state.writer(writer) else {
        return Ok(None);
    };
    let old = w.forgot.as_ref();
    if old.is_some_and(|f| floor < f.through) {
        return Ok(None);
    }
    // A seal-only writer becomes one whose fencing state is kept for
    // good: only within the appenders' bound.
    if old.is_none() && w.epochs.is_empty() && appenders(state) >= MAX_WRITERS {
        return Ok(None);
    }
    // ALLOC: at most MAX_LISTED epochs. An epoch dropped stays dropped:
    // a stale read at the same floor never lists it back.
    let mut kept: Vec<u64> = listed
        .iter()
        .copied()
        .filter(|&e| e <= floor)
        .filter(|e| old.is_none_or(|o| *e > o.through || o.kept.binary_search(e).is_ok()))
        .collect();
    kept.sort_unstable();
    kept.dedup();
    let forgot = Forgot {
        through: floor,
        kept,
    };
    // ALLOC: at most the writer's live epochs, MAX_EPOCHS.
    let epochs: Vec<u64> = w
        .epochs
        .keys()
        .copied()
        .filter(|&e| forgot.dropped(e))
        .collect();
    if epochs.is_empty() && old == Some(&forgot) {
        return Ok(None);
    }
    Ok(Some(ForgetPlan { epochs, forgot }))
}

/// A read's range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadRange<'a> {
    /// The writer whose log is read.
    pub writer: &'a str,
    /// The epoch read.
    pub epoch: u64,
    /// The first ordinal wanted.
    pub from: u64,
    /// The last ordinal wanted: the epoch's closed last entry, `L`.
    pub to: u64,
    /// Bytes past which the read stops, after its first entry.
    pub max_bytes: usize,
    /// Whether to answer each entry's leading bytes only: its first
    /// [`HEADER_PREFIX_BYTES`] and the header length the last four of them
    /// hold (big-endian), the node log's prefix and header. The whole
    /// entry is still read from disk and checked; `max_bytes` then counts
    /// the bytes answered, and the entries read stop past
    /// [`MAX_READ_BYTES`] as a whole read's do.
    pub headers: bool,
}

/// The leading bytes of an entry that give its header's length: the node
/// log's magic, version and header length.
pub const HEADER_PREFIX_BYTES: usize = 9;

/// Decides a read: the entries' locations and why it stops. `live` allows
/// an epoch not sealed (the writer's own copy, in process).
pub(crate) fn read(
    state: &State,
    r: &ReadRange<'_>,
    live: bool,
) -> Result<(Vec<(u64, Loc)>, ReadEnd), Refusal> {
    let w = state.writer(r.writer);
    let meta = w.map(|w| w.meta).unwrap_or_default();
    if !live && !sealed(meta, r.epoch) {
        return Err(Refusal::NotSealed);
    }
    let Some(e) = w.and_then(|w| w.epochs.get(&r.epoch)) else {
        return Ok((Vec::new(), ReadEnd::Lacks(r.from)));
    };
    if r.from < e.meta.trim {
        return Err(Refusal::Trimmed { trim: e.meta.trim });
    }
    let max_bytes = r.max_bytes.min(MAX_READ_BYTES);
    // ALLOC: at most MAX_READ_ENTRIES locations, 40 B each.
    let mut out = Vec::new();
    let mut bytes = 0usize;
    // Entry bytes read from disk: at most MAX_READ_BYTES, or the first
    // entry alone.
    let mut disk = 0usize;
    let mut o = r.from;
    while o <= r.to {
        let Some(loc) = e.loc(o) else {
            return Ok((out, ReadEnd::Lacks(o)));
        };
        // A headers read counts the bytes it answers as it reads them
        // (`replica::read`); the whole entries it reads from disk are
        // bounded here as a whole read's are.
        let body = if r.headers { 0 } else { loc.len as usize };
        let len = body.saturating_add(READ_ENTRY_OVERHEAD);
        let read = disk.saturating_add(loc.len as usize);
        if !out.is_empty()
            && (bytes.saturating_add(len) > max_bytes
                || read > MAX_READ_BYTES
                || out.len() >= MAX_READ_ENTRIES)
        {
            return Ok((out, ReadEnd::More(o)));
        }
        bytes = bytes.saturating_add(len);
        disk = read;
        out.push((o, loc));
        match o.checked_add(1) {
            Some(next) => o = next,
            None => break,
        }
    }
    Ok((out, ReadEnd::Done))
}
