//! The byte form of an operation and the cursor that reads it back, shared
//! by the log and the wire.

use crate::command::Op;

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
        _ => return None,
    })
}
