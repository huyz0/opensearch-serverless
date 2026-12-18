//! The byte form of a remote export ([ADR 0909] P7): what the root group's
//! leader asks a data group's leader, and what it answers.
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use oss_state::backup::Entry;
use oss_state::range::RangeState;

/// The form this node writes and reads.
const VERSION: u8 = 1;
/// The longest key or reason carried.
const MAX_TEXT: usize = 1 << 10;
/// The most bytes a range's bounds take.
const MAX_RANGE: usize = 1 << 20;

/// An ask to export one group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The group.
    pub group: u64,
    /// The index of the group's entry in the last set (0 for none): a
    /// replica behind it refuses.
    pub have_index: u64,
    /// The object key of that entry (empty for none): a snapshot under the
    /// same key is not uploaded again.
    pub have_key: String,
    /// The backup target the asker writes to: a holder backing up
    /// elsewhere refuses.
    pub target: u64,
}

/// What a group's leader answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The export or upload is running: ask again.
    Working,
    /// This node does not lead the group.
    NotLeader,
    /// This node does not hold the group.
    NotHeld,
    /// Too many exports are waiting here: ask again later.
    Busy,
    /// This replica's snapshot is behind the last set's.
    Behind,
    /// The snapshot is the one the last set names.
    Unchanged(RangeState),
    /// The snapshot was uploaded as this entry.
    Done(Entry, RangeState),
    /// The export or upload failed.
    Failed(String),
    /// This node backs up to another target, or to none.
    OtherTarget,
}

// Bytes appended in little-endian order.
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    // Cut on a character boundary, so a long reason still reads back; a
    // key is a few dozen ASCII bytes.
    let n = text.floor_char_boundary(MAX_TEXT);
    let bytes = text.as_bytes().get(..n).unwrap_or_default();
    put_u64(out, n as u64);
    out.extend_from_slice(bytes);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

// A reader over a body.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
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

    fn bytes(&mut self, max: usize) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u64()?).ok()?;
        if n > max {
            return None;
        }
        self.take(n)
    }

    fn text(&mut self) -> Option<String> {
        Some(std::str::from_utf8(self.bytes(MAX_TEXT)?).ok()?.to_owned())
    }

    fn range(&mut self) -> Option<RangeState> {
        RangeState::decode(self.bytes(MAX_RANGE)?)
    }

    fn done(&self) -> bool {
        self.0.is_empty()
    }
}

impl Ask {
    /// The byte form.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: a few dozen bytes and one key.
        let mut out = vec![VERSION];
        put_u64(&mut out, self.group);
        put_u64(&mut out, self.have_index);
        put_text(&mut out, &self.have_key);
        put_u64(&mut out, self.target);
        out
    }

    /// Reads the byte form; `None` for anything else.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        if r.u8()? != VERSION {
            return None;
        }
        let ask = Self {
            group: r.u64()?,
            have_index: r.u64()?,
            have_key: r.text()?,
            target: r.u64()?,
        };
        r.done().then_some(ask)
    }
}

impl Answer {
    /// The byte form.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: an entry and a range's bounds, two keys at most.
        let mut out = vec![VERSION];
        match self {
            Self::Working => out.push(0),
            Self::NotLeader => out.push(1),
            Self::NotHeld => out.push(2),
            Self::Busy => out.push(3),
            Self::Behind => out.push(4),
            Self::Unchanged(range) => {
                out.push(5);
                put_bytes(&mut out, &range.encode());
            }
            Self::Done(e, range) => {
                out.push(6);
                for v in [e.group, e.index, e.term, e.digest, e.len, u64::from(e.crc)] {
                    put_u64(&mut out, v);
                }
                put_text(&mut out, &e.key);
                put_bytes(&mut out, &range.encode());
            }
            Self::Failed(why) => {
                out.push(7);
                put_text(&mut out, why);
            }
            Self::OtherTarget => out.push(8),
        }
        out
    }

    /// Reads the byte form; `None` for anything else.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        if r.u8()? != VERSION {
            return None;
        }
        let answer = match r.u8()? {
            0 => Self::Working,
            1 => Self::NotLeader,
            2 => Self::NotHeld,
            3 => Self::Busy,
            4 => Self::Behind,
            5 => Self::Unchanged(r.range()?),
            6 => {
                let (group, index, term, digest, len) =
                    (r.u64()?, r.u64()?, r.u64()?, r.u64()?, r.u64()?);
                let crc = u32::try_from(r.u64()?).ok()?;
                let key = r.text()?;
                let entry = Entry {
                    group,
                    index,
                    term,
                    digest,
                    len,
                    crc,
                    key,
                };
                Self::Done(entry, r.range()?)
            }
            7 => Self::Failed(r.text()?),
            8 => Self::OtherTarget,
            _ => return None,
        };
        r.done().then_some(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_and_answers_read_back_and_junk_is_refused() {
        let ask = Ask {
            group: 9,
            have_index: 4,
            have_key: "groups/9/x".into(),
            target: 77,
        };
        assert_eq!(Ask::decode(&ask.encode()), Some(ask.clone()));
        let range = RangeState::default();
        let entry = Entry {
            group: 9,
            index: 5,
            term: 2,
            digest: 3,
            len: 10,
            crc: 11,
            key: "k".into(),
        };
        for a in [
            Answer::Working,
            Answer::NotLeader,
            Answer::NotHeld,
            Answer::Busy,
            Answer::Behind,
            Answer::Unchanged(range.clone()),
            Answer::Done(entry, range),
            Answer::Failed("why".into()),
            Answer::OtherTarget,
        ] {
            assert_eq!(Answer::decode(&a.encode()), Some(a));
        }
        let mut long = ask.encode();
        long.push(0);
        assert_eq!(Ask::decode(&long), None);
        assert_eq!(Ask::decode(&[2]), None);
        assert_eq!(Answer::decode(&[VERSION, 99]), None);
    }
}
