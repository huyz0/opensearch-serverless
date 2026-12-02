//! The `membership` point's bytes: a call in, an answer out
//! (docs/specs/membership-plugin-point AC-2).
//!
//! Little-endian, length-prefixed, version byte first, the same rules as the
//! `lifecycle` point: every length is checked against its bound before
//! anything is allocated, and a decode refuses trailing bytes.

use crate::rest::CodecError;

const VERSION: u8 = 1;
const START: u8 = 1;
const POLL: u8 = 2;
const STOP: u8 = 3;

/// The most bytes of a candidate's id or address.
pub const MAX_PART_BYTES: usize = 256;

/// The most candidates one answer lists.
pub const MAX_CANDIDATES: usize = 1024;

/// Who a platform says might be a member, or this node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The node id, when the platform can name it.
    pub node_id: Option<String>,
    /// Where the platform says it is.
    pub address: String,
}

/// What the host asks of the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// This node is here: announce it and list the platform.
    Start(Candidate),
    /// What changed since the answer marked `token`.
    Poll(u64),
    /// This node is leaving.
    Stop(Candidate),
}

/// What the plugin answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The mark of this state of the platform.
    pub token: u64,
    /// The candidates, when the state changed.
    pub items: Option<Vec<Candidate>>,
}

fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], CodecError> {
    if bytes.len() < n {
        return Err(CodecError::Short);
    }
    let (head, rest) = bytes.split_at(n);
    *bytes = rest;
    Ok(head)
}

fn word(bytes: &mut &[u8]) -> Result<usize, CodecError> {
    let b = take(bytes, 2)?;
    Ok(usize::from(u16::from_le_bytes([
        b.first().copied().unwrap_or(0),
        b.get(1).copied().unwrap_or(0),
    ])))
}

fn part(bytes: &mut &[u8]) -> Result<String, CodecError> {
    let n = word(bytes)?;
    if n > MAX_PART_BYTES {
        return Err(CodecError::Bound);
    }
    let raw = take(bytes, n)?;
    // ALLOC: at most MAX_PART_BYTES, checked above.
    std::str::from_utf8(raw)
        .map(str::to_owned)
        .map_err(|_| CodecError::Text)
}

fn number(bytes: &mut &[u8]) -> Result<u64, CodecError> {
    let mut n = [0_u8; 8];
    n.copy_from_slice(take(bytes, 8)?);
    Ok(u64::from_le_bytes(n))
}

fn version(bytes: &mut &[u8]) -> Result<(), CodecError> {
    if take(bytes, 1)?.first().copied() == Some(VERSION) {
        Ok(())
    } else {
        Err(CodecError::Version)
    }
}

fn put_candidate(out: &mut Vec<u8>, c: &Candidate) {
    put(out, c.node_id.as_deref().unwrap_or(""));
    put(out, &c.address);
}

fn candidate(bytes: &mut &[u8]) -> Result<Candidate, CodecError> {
    let id = part(bytes)?;
    Ok(Candidate {
        node_id: (!id.is_empty()).then_some(id),
        address: part(bytes)?,
    })
}

impl Call {
    /// The call's bytes.
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: one call, two short parts and a number.
        let mut out = vec![VERSION];
        match self {
            Self::Start(me) | Self::Stop(me) => {
                out.push(if matches!(self, Self::Start(_)) {
                    START
                } else {
                    STOP
                });
                put_candidate(&mut out, me);
            }
            Self::Poll(token) => {
                out.push(POLL);
                out.extend_from_slice(&token.to_le_bytes());
            }
        }
        out
    }

    /// A call from bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CodecError> {
        let mut i = bytes;
        version(&mut i)?;
        let op = take(&mut i, 1)?.first().copied().unwrap_or(0);
        let call = match op {
            START => Self::Start(candidate(&mut i)?),
            STOP => Self::Stop(candidate(&mut i)?),
            POLL => Self::Poll(number(&mut i)?),
            _ => return Err(CodecError::Version),
        };
        if i.is_empty() {
            Ok(call)
        } else {
            Err(CodecError::Trailing)
        }
    }
}

impl Answer {
    /// The answer's bytes.
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: one answer, at most MAX_CANDIDATES candidates.
        let mut out = vec![VERSION, u8::from(self.items.is_some())];
        out.extend_from_slice(&self.token.to_le_bytes());
        if let Some(items) = &self.items {
            out.extend_from_slice(&u16::try_from(items.len()).unwrap_or(u16::MAX).to_le_bytes());
            for c in items {
                put_candidate(&mut out, c);
            }
        }
        out
    }

    /// An answer from bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CodecError> {
        let mut i = bytes;
        version(&mut i)?;
        let changed = take(&mut i, 1)?.first().copied().unwrap_or(0);
        let token = number(&mut i)?;
        let items = match changed {
            0 => None,
            1 => {
                let n = word(&mut i)?;
                if n > MAX_CANDIDATES {
                    return Err(CodecError::Bound);
                }
                // ALLOC: at most MAX_CANDIDATES, checked above.
                let mut items = Vec::with_capacity(n.min(i.len() / 4));
                for _ in 0..n {
                    items.push(candidate(&mut i)?);
                }
                Some(items)
            }
            _ => return Err(CodecError::Version),
        };
        if i.is_empty() {
            Ok(Self { token, items })
        } else {
            Err(CodecError::Trailing)
        }
    }
}
