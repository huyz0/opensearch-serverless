//! Small pieces of the byte form shared by the codecs in the parent.

use crate::NodeId;
use crate::command::{Change, Query, Reply};
use crate::opcodec::{Cursor, put_str};

pub(super) fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub(super) fn put_bool(out: &mut Vec<u8>, v: bool) {
    out.push(u8::from(v));
}

pub(super) fn get_bool(c: &mut Cursor<'_>) -> Option<bool> {
    match c.u8()? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

pub(super) fn get_string(c: &mut Cursor<'_>) -> Option<String> {
    String::from_utf8(c.bytes()?.to_vec()).ok()
}

pub(super) fn put_opt_str(out: &mut Vec<u8>, v: Option<&str>) {
    out.push(u8::from(v.is_some()));
    if let Some(k) = v {
        put_str(out, k.as_bytes());
    }
}

pub(super) fn get_opt_str(c: &mut Cursor<'_>) -> Option<Option<String>> {
    match c.u8()? {
        0 => Some(None),
        1 => Some(Some(get_string(c)?)),
        _ => None,
    }
}

pub(super) fn finish<T>(c: &Cursor<'_>, value: T) -> Option<T> {
    c.0.is_empty().then_some(value)
}

pub(super) fn put_progress(out: &mut Vec<u8>, last: u64, peers: &[(NodeId, u64, bool)]) {
    put_u64(out, last);
    put_u64(out, u64::try_from(peers.len()).unwrap_or(u64::MAX));
    for (id, matched, heard) in peers {
        put_u64(out, *id);
        put_u64(out, *matched);
        put_bool(out, *heard);
    }
}

pub(super) fn get_progress(c: &mut Cursor<'_>) -> Option<Reply> {
    let last = c.u64()?;
    let n = usize::try_from(c.u64()?).ok()?;
    // A group has at most 9 members.
    if n > crate::members::MAX_MEMBERS {
        return None;
    }
    // ALLOC: at most MAX_MEMBERS peers.
    let mut peers = Vec::with_capacity(n);
    for _ in 0..n {
        peers.push((c.u64()?, c.u64()?, get_bool(c)?));
    }
    Some(Reply::Progress { last, peers })
}

// A count, then each change: index, key, whether it holds a generation,
// the generation.
pub(super) fn put_changes(out: &mut Vec<u8>, events: &[Change]) {
    out.extend_from_slice(
        &u32::try_from(events.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    for e in events {
        put_u64(out, e.index);
        put_str(out, e.key.as_bytes());
        put_bool(out, e.generation.is_some());
        put_u64(out, e.generation.unwrap_or(0));
    }
}

pub(super) fn get_changes(c: &mut Cursor<'_>) -> Option<Vec<Change>> {
    let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
    // A change takes at least 21 bytes with its lengths.
    if n > c.0.len() / 21 {
        return None;
    }
    // ALLOC: at most one change per 21 bytes left, and 1,024 up front.
    let mut events = Vec::with_capacity(n.min(1_024));
    for _ in 0..n {
        let index = c.u64()?;
        let key = get_string(c)?;
        let has = get_bool(c)?;
        let g = c.u64()?;
        events.push(Change {
            index,
            key,
            generation: has.then_some(g),
        });
    }
    Some(events)
}

// A watch's fields after its tag.
pub(super) fn put_watch(out: &mut Vec<u8>, query: &Query) {
    if let Query::Watch {
        after,
        prefix,
        max,
        hold_ms,
    } = query
    {
        put_bool(out, after.is_some());
        put_u64(out, after.unwrap_or(0));
        put_str(out, prefix.as_bytes());
        put_u64(out, u64::try_from(*max).unwrap_or(u64::MAX));
        put_u64(out, *hold_ms);
    }
}

pub(super) fn get_watch(c: &mut Cursor<'_>) -> Option<Query> {
    let has = get_bool(c)?;
    let after = c.u64()?;
    Some(Query::Watch {
        after: has.then_some(after),
        prefix: get_string(c)?,
        max: usize::try_from(c.u64()?).ok()?,
        hold_ms: c.u64()?,
    })
}

// A watch's answer after its tag: token, whether it was cut, the changes.
pub(super) fn put_watched(out: &mut Vec<u8>, reply: &Reply) {
    if let Reply::Watched {
        events,
        token,
        more,
    } = reply
    {
        put_u64(out, *token);
        put_bool(out, *more);
        put_changes(out, events);
    }
}

pub(super) fn get_watched(c: &mut Cursor<'_>) -> Option<Reply> {
    let token = c.u64()?;
    let more = get_bool(c)?;
    Some(Reply::Watched {
        events: get_changes(c)?,
        token,
        more,
    })
}

// A listing with values after its tag: prefix, whether it resumes, the key
// it resumes after, the byte bound.
pub(super) fn put_list_values(out: &mut Vec<u8>, query: &Query) {
    if let Query::ListValues {
        prefix,
        start_after,
        max_bytes,
    } = query
    {
        put_str(out, prefix.as_bytes());
        put_opt_str(out, start_after.as_deref());
        put_u64(out, *max_bytes);
    }
}

pub(super) fn get_list_values(c: &mut Cursor<'_>) -> Option<Query> {
    Some(Query::ListValues {
        prefix: get_string(c)?,
        start_after: get_opt_str(c)?,
        max_bytes: c.u64()?,
    })
}

// A page of values after its tag: whether it was cut, a count, then each
// register's key, generation and value.
pub(super) fn put_values(out: &mut Vec<u8>, reply: &Reply) {
    if let Reply::Values { entries, truncated } = reply {
        put_bool(out, *truncated);
        out.extend_from_slice(
            &u32::try_from(entries.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for (key, generation, value) in entries {
            put_str(out, key.as_bytes());
            put_u64(out, *generation);
            put_str(out, value);
        }
    }
}

pub(super) fn get_values(c: &mut Cursor<'_>) -> Option<Reply> {
    let truncated = get_bool(c)?;
    let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
    // A register takes at least 16 bytes with its lengths and generation.
    if n > c.0.len() / 16 {
        return None;
    }
    // ALLOC: at most one register per 16 bytes left, and 1,024 up front.
    let mut entries = Vec::with_capacity(n.min(1_024));
    for _ in 0..n {
        let key = get_string(c)?;
        let generation = c.u64()?;
        entries.push((key, generation, c.bytes()?.to_vec()));
    }
    Some(Reply::Values { entries, truncated })
}
