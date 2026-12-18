//! The byte form of what crosses the network ([ADR 0904]): replica
//! messages, client requests and their answers. Little-endian, no
//! padding, every length checked against what is left, so a hostile or
//! damaged message decodes to `None`, never to a panic or an allocation
//! past its own size.
//!
//! [ADR 0904]: ../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use oss_blob::register::SwapOutcome;

use crate::command::{Change, Op, Query, Reply};
use crate::opcodec::{Cursor, get_op, put_op, put_str};

mod helpers;
use crate::raft::{Entry, Msg};
use helpers::{finish, get_bool, get_opt_str, get_string, put_bool, put_opt_str, put_u64};

/// The most bytes a message or request may take on the wire; a larger
/// input is refused before it is read.
pub const MAX_WIRE: usize = 24 << 20;

/// A client's call to the group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// A change.
    Op(Op),
    /// A question.
    Query(Query),
}

/// The reasons a write can be refused, by wire code; an unknown code reads
/// as the last.
const REASONS: [&str; 6] = [
    "invalid key",
    "register value too long",
    "register generation out of range",
    "state store is full",
    "a page must hold a key",
    "refused",
];

/// Appends the bytes of `msg` to `out`.
pub fn encode_msg(msg: &Msg, out: &mut Vec<u8>) {
    match msg {
        Msg::PreVote {
            term,
            last_index,
            last_term,
        } => {
            out.push(1);
            for v in [term, last_index, last_term] {
                put_u64(out, *v);
            }
        }
        Msg::PreVoteReply { term, granted } => {
            out.push(2);
            put_u64(out, *term);
            put_bool(out, *granted);
        }
        Msg::Vote {
            term,
            last_index,
            last_term,
        } => {
            out.push(3);
            for v in [term, last_index, last_term] {
                put_u64(out, *v);
            }
        }
        Msg::VoteReply { term, granted } => {
            out.push(4);
            put_u64(out, *term);
            put_bool(out, *granted);
        }
        Msg::Append {
            term,
            prev_index,
            prev_term,
            entries,
            commit,
            ctx,
        } => {
            out.push(5);
            for v in [term, prev_index, prev_term, commit, ctx] {
                put_u64(out, *v);
            }
            out.extend_from_slice(
                &u32::try_from(entries.len())
                    .unwrap_or(u32::MAX)
                    .to_le_bytes(),
            );
            for e in entries {
                put_u64(out, e.term);
                put_u64(out, e.index);
                put_op(out, &e.op);
            }
        }
        Msg::SnapChunk {
            term,
            index,
            snap_term,
            offset,
            data,
            done,
        } => {
            out.push(6);
            for v in [term, index, snap_term, offset] {
                put_u64(out, *v);
            }
            put_str(out, data);
            put_bool(out, *done);
        }
        Msg::SnapAck {
            term,
            index,
            offset,
            done,
        } => {
            out.push(7);
            for v in [term, index, offset] {
                put_u64(out, *v);
            }
            put_bool(out, *done);
        }
        Msg::AppendReply {
            term,
            success,
            index,
            ctx,
        } => {
            out.push(8);
            put_u64(out, *term);
            put_bool(out, *success);
            put_u64(out, *index);
            put_u64(out, *ctx);
        }
        Msg::Quiesce { term, index } => {
            out.push(9);
            put_u64(out, *term);
            put_u64(out, *index);
        }
    }
}

/// Reads a message; `None` if the bytes are not exactly one.
pub fn decode_msg(bytes: &[u8]) -> Option<Msg> {
    if bytes.len() > MAX_WIRE {
        return None;
    }
    let mut c = Cursor(bytes);
    let msg = match c.u8()? {
        1 => Msg::PreVote {
            term: c.u64()?,
            last_index: c.u64()?,
            last_term: c.u64()?,
        },
        2 => Msg::PreVoteReply {
            term: c.u64()?,
            granted: get_bool(&mut c)?,
        },
        3 => Msg::Vote {
            term: c.u64()?,
            last_index: c.u64()?,
            last_term: c.u64()?,
        },
        4 => Msg::VoteReply {
            term: c.u64()?,
            granted: get_bool(&mut c)?,
        },
        5 => {
            let (term, prev_index, prev_term, commit, ctx) =
                (c.u64()?, c.u64()?, c.u64()?, c.u64()?, c.u64()?);
            let n = u32::from_le_bytes(c.take(4)?.try_into().ok()?);
            // Each entry takes at least 17 bytes, which bounds the count.
            let n = usize::try_from(n).ok()?;
            if n > c.0.len() / 17 {
                return None;
            }
            let mut entries = Vec::with_capacity(n.min(1_024));
            for _ in 0..n {
                entries.push(Entry {
                    term: c.u64()?,
                    index: c.u64()?,
                    op: get_op(&mut c)?,
                });
            }
            Msg::Append {
                term,
                prev_index,
                prev_term,
                entries,
                commit,
                ctx,
            }
        }
        6 => Msg::SnapChunk {
            term: c.u64()?,
            index: c.u64()?,
            snap_term: c.u64()?,
            offset: c.u64()?,
            data: c.bytes()?.to_vec(),
            done: get_bool(&mut c)?,
        },
        7 => Msg::SnapAck {
            term: c.u64()?,
            index: c.u64()?,
            offset: c.u64()?,
            done: get_bool(&mut c)?,
        },
        8 => Msg::AppendReply {
            term: c.u64()?,
            success: get_bool(&mut c)?,
            index: c.u64()?,
            ctx: c.u64()?,
        },
        9 => Msg::Quiesce {
            term: c.u64()?,
            index: c.u64()?,
        },
        _ => return None,
    };
    finish(&c, msg)
}

/// Appends the bytes of `request` to `out`.
pub fn encode_request(request: &Request, out: &mut Vec<u8>) {
    match request {
        Request::Op(op) => {
            out.push(1);
            put_op(out, op);
        }
        Request::Query(Query::Get { key }) => {
            out.push(2);
            put_str(out, key.as_bytes());
        }
        Request::Query(Query::List {
            prefix,
            start_after,
            max,
        }) => {
            out.push(3);
            put_str(out, prefix.as_bytes());
            put_bool(out, start_after.is_some());
            put_str(out, start_after.as_deref().unwrap_or("").as_bytes());
            put_u64(out, u64::try_from(*max).unwrap_or(u64::MAX));
        }
        Request::Query(Query::Range) => out.push(5),
        Request::Query(Query::SplitPoint) => out.push(6),
        Request::Query(Query::Members) => out.push(7),
        Request::Query(Query::Progress) => out.push(8),
        Request::Query(Query::Changes { after, prefix, max }) => {
            out.push(4);
            put_u64(out, *after);
            put_str(out, prefix.as_bytes());
            put_u64(out, u64::try_from(*max).unwrap_or(u64::MAX));
        }
    }
}

/// Reads a request; `None` if the bytes are not exactly one.
pub fn decode_request(bytes: &[u8]) -> Option<Request> {
    if bytes.len() > MAX_WIRE {
        return None;
    }
    let mut c = Cursor(bytes);
    let request = match c.u8()? {
        1 => Request::Op(get_op(&mut c)?),
        2 => Request::Query(Query::Get {
            key: get_string(&mut c)?,
        }),
        3 => {
            let prefix = get_string(&mut c)?;
            let has = get_bool(&mut c)?;
            let after = get_string(&mut c)?;
            let max = usize::try_from(c.u64()?).ok()?;
            Request::Query(Query::List {
                prefix,
                start_after: has.then_some(after),
                max,
            })
        }
        5 => Request::Query(Query::Range),
        6 => Request::Query(Query::SplitPoint),
        7 => Request::Query(Query::Members),
        8 => Request::Query(Query::Progress),
        4 => Request::Query(Query::Changes {
            after: c.u64()?,
            prefix: get_string(&mut c)?,
            max: usize::try_from(c.u64()?).ok()?,
        }),
        _ => return None,
    };
    finish(&c, request)
}

/// Appends the bytes of `reply` to `out`.
pub fn encode_reply(reply: &Reply, out: &mut Vec<u8>) {
    match reply {
        Reply::Done => out.push(1),
        Reply::Swap(SwapOutcome::Applied(g)) => {
            out.push(2);
            put_u64(out, *g);
        }
        Reply::Swap(SwapOutcome::Conflict(held)) => {
            out.push(3);
            put_bool(out, held.is_some());
            put_u64(out, held.unwrap_or(0));
        }
        Reply::Deleted(applied) => {
            out.push(4);
            put_bool(out, *applied);
        }
        Reply::Value(v) => {
            out.push(5);
            put_bool(out, v.is_some());
            let (g, bytes) = v.as_ref().map_or((0, &[][..]), |(g, b)| (*g, b.as_slice()));
            put_u64(out, g);
            put_str(out, bytes);
        }
        Reply::Page { keys, truncated } => {
            out.push(6);
            put_bool(out, *truncated);
            out.extend_from_slice(&u32::try_from(keys.len()).unwrap_or(u32::MAX).to_le_bytes());
            for (k, len) in keys {
                put_str(out, k.as_bytes());
                put_u64(out, *len);
            }
        }
        Reply::Refused(why) => {
            out.push(7);
            let code = REASONS
                .iter()
                .position(|r| r == why)
                .unwrap_or(REASONS.len().saturating_sub(1));
            out.push(u8::try_from(code).unwrap_or(0));
        }
        Reply::NotLeader(hint) => {
            out.push(8);
            put_bool(out, hint.is_some());
            put_u64(out, hint.unwrap_or(0));
        }
        Reply::Busy => out.push(9),
        Reply::Ambiguous => out.push(10),
        Reply::Changes { events, token } => {
            out.push(11);
            put_u64(out, *token);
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
        Reply::TooOld => out.push(12),
        Reply::WrongRange { start, end, epoch } => {
            out.push(13);
            put_str(out, start.as_bytes());
            put_opt_str(out, end.as_deref());
            out.extend_from_slice(&epoch.to_le_bytes());
        }
        Reply::SplitPoint { used, max, at } => {
            out.push(16);
            out.extend_from_slice(&used.to_le_bytes());
            out.extend_from_slice(&max.to_le_bytes());
            put_opt_str(out, at.as_deref());
        }
        Reply::Range(state) => {
            out.push(15);
            put_str(out, &state.encode());
        }
        Reply::Members(bytes) => {
            out.push(17);
            put_str(out, bytes);
        }
        Reply::Progress { last, peers } => {
            out.push(18);
            out.extend_from_slice(&last.to_le_bytes());
            put_u64(out, u64::try_from(peers.len()).unwrap_or(u64::MAX));
            for (id, matched, heard) in peers {
                out.extend_from_slice(&id.to_le_bytes());
                out.extend_from_slice(&matched.to_le_bytes());
                put_bool(out, *heard);
            }
        }
        Reply::Moving { at, child } => {
            out.push(14);
            put_str(out, at.as_bytes());
            out.extend_from_slice(&child.to_le_bytes());
        }
    }
}

/// Reads a reply; `None` if the bytes are not exactly one.
pub fn decode_reply(bytes: &[u8]) -> Option<Reply> {
    if bytes.len() > MAX_WIRE {
        return None;
    }
    let mut c = Cursor(bytes);
    let reply = match c.u8()? {
        1 => Reply::Done,
        2 => Reply::Swap(SwapOutcome::Applied(c.u64()?)),
        3 => {
            let has = get_bool(&mut c)?;
            let g = c.u64()?;
            Reply::Swap(SwapOutcome::Conflict(has.then_some(g)))
        }
        4 => Reply::Deleted(get_bool(&mut c)?),
        5 => {
            let has = get_bool(&mut c)?;
            let g = c.u64()?;
            let v = c.bytes()?.to_vec();
            Reply::Value(has.then_some((g, v)))
        }
        6 => {
            let truncated = get_bool(&mut c)?;
            let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
            // A key takes at least 12 bytes with its length.
            if n > c.0.len() / 12 {
                return None;
            }
            let mut keys = Vec::with_capacity(n.min(1_024));
            for _ in 0..n {
                keys.push((get_string(&mut c)?, c.u64()?));
            }
            Reply::Page { keys, truncated }
        }
        7 => Reply::Refused(
            REASONS
                .get(usize::from(c.u8()?))
                .copied()
                .unwrap_or("refused"),
        ),
        8 => {
            let has = get_bool(&mut c)?;
            let id = c.u64()?;
            Reply::NotLeader(has.then_some(id))
        }
        9 => Reply::Busy,
        10 => Reply::Ambiguous,
        11 => {
            let token = c.u64()?;
            let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
            // A change takes at least 21 bytes with its lengths.
            if n > c.0.len() / 21 {
                return None;
            }
            let mut events = Vec::with_capacity(n.min(1_024));
            for _ in 0..n {
                let index = c.u64()?;
                let key = get_string(&mut c)?;
                let has = get_bool(&mut c)?;
                let g = c.u64()?;
                events.push(Change {
                    index,
                    key,
                    generation: has.then_some(g),
                });
            }
            Reply::Changes { events, token }
        }
        12 => Reply::TooOld,
        13 => {
            let start = get_string(&mut c)?;
            let end = get_opt_str(&mut c)?;
            Reply::WrongRange {
                start,
                end,
                epoch: c.u64()?,
            }
        }
        16 => Reply::SplitPoint {
            used: c.u64()?,
            max: c.u64()?,
            at: get_opt_str(&mut c)?,
        },
        17 => Reply::Members(c.bytes()?.to_vec()),
        18 => {
            let last = c.u64()?;
            let n = usize::try_from(c.u64()?).ok()?;
            // A group has at most 9 members.
            if n > crate::members::MAX_MEMBERS {
                return None;
            }
            let mut peers = Vec::with_capacity(n);
            for _ in 0..n {
                peers.push((c.u64()?, c.u64()?, get_bool(&mut c)?));
            }
            Reply::Progress { last, peers }
        }
        15 => Reply::Range(Box::new(crate::range::RangeState::decode(c.bytes()?)?)),
        14 => Reply::Moving {
            at: String::from_utf8(c.bytes()?.to_vec()).ok()?,
            child: c.u64()?,
        },
        _ => return None,
    };
    finish(&c, reply)
}
