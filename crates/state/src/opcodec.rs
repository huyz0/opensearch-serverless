//! The byte form of an operation and the cursor that reads it back, shared
//! by the log and the wire.

use crate::command::Op;
use crate::members::MemberOp;
use crate::range::RangeOp;

pub(crate) fn put_str(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(bytes);
}

pub(crate) fn put_op(out: &mut Vec<u8>, op: &Op) {
    match op {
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
        Op::Member(MemberOp::AddLearner { id, node }) => {
            out.push(4);
            out.extend_from_slice(&id.to_le_bytes());
            put_str(out, node.as_bytes());
        }
        Op::Member(MemberOp::Promote { id }) => {
            out.push(5);
            out.extend_from_slice(&id.to_le_bytes());
        }
        Op::Member(MemberOp::Remove { id }) => {
            out.push(6);
            out.extend_from_slice(&id.to_le_bytes());
        }
        Op::Range(RangeOp::Init { start, end }) => {
            out.push(8);
            put_str(out, start.as_bytes());
            match end {
                Some(e) => {
                    out.push(1);
                    put_str(out, e.as_bytes());
                }
                None => out.push(0),
            }
        }
        Op::Range(RangeOp::Split {
            at,
            child,
            replicas,
        }) => {
            out.push(9);
            put_str(out, at.as_bytes());
            out.extend_from_slice(&child.to_le_bytes());
            out.push(u8::try_from(replicas.len()).unwrap_or(u8::MAX));
            for r in replicas {
                out.extend_from_slice(&r.to_le_bytes());
            }
        }
        Op::Range(RangeOp::Shrink { child }) => {
            out.push(10);
            out.extend_from_slice(&child.to_le_bytes());
        }
        Op::Range(RangeOp::CancelSplit { child }) => {
            out.push(11);
            out.extend_from_slice(&child.to_le_bytes());
        }
        Op::Member(MemberOp::Bootstrap { voters }) => {
            out.push(7);
            out.extend_from_slice(
                &u32::try_from(voters.len())
                    .unwrap_or(u32::MAX)
                    .to_le_bytes(),
            );
            for v in voters {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
}

pub(crate) struct Cursor<'a>(pub(crate) &'a [u8]);

impl<'a> Cursor<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        self.take(1).and_then(|b| b.first().copied())
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    }
    pub(crate) fn bytes(&mut self) -> Option<&'a [u8]> {
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        self.take(usize::try_from(u32::from_le_bytes(b)).ok()?)
    }
}

pub(crate) fn get_op(c: &mut Cursor<'_>) -> Option<Op> {
    Some(match c.u8()? {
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
        4 => Op::Member(MemberOp::AddLearner {
            id: c.u64()?,
            node: String::from_utf8(c.bytes()?.to_vec()).ok()?,
        }),
        5 => Op::Member(MemberOp::Promote { id: c.u64()? }),
        6 => Op::Member(MemberOp::Remove { id: c.u64()? }),
        7 => {
            let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
            if n > c.0.len() / 8 {
                return None;
            }
            let mut voters = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                voters.push(c.u64()?);
            }
            Op::Member(MemberOp::Bootstrap { voters })
        }
        8 => Op::Range(RangeOp::Init {
            start: String::from_utf8(c.bytes()?.to_vec()).ok()?,
            end: match c.u8()? {
                0 => None,
                1 => Some(String::from_utf8(c.bytes()?.to_vec()).ok()?),
                _ => return None,
            },
        }),
        9 => {
            let at = String::from_utf8(c.bytes()?.to_vec()).ok()?;
            let child = c.u64()?;
            let n = usize::from(c.u8()?);
            if n > crate::range::MAX_REPLICAS {
                return None;
            }
            let mut replicas = Vec::with_capacity(n);
            for _ in 0..n {
                replicas.push(c.u64()?);
            }
            Op::Range(RangeOp::Split {
                at,
                child,
                replicas,
            })
        }
        10 => Op::Range(RangeOp::Shrink { child: c.u64()? }),
        11 => Op::Range(RangeOp::CancelSplit { child: c.u64()? }),
        _ => return None,
    })
}
