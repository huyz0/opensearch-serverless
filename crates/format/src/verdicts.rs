//! The register that counts death verdicts, so the cap on revokes a minute
//! holds across the cluster and not once for every observer.
//!
//! New in the Rust node; the Java shell never reads it. The key is under the
//! members prefix (`cluster/members/members-verdicts`) and holds each recent
//! verdict as a line, oldest first: its time in epoch milliseconds, a space,
//! and who it was about (`node#ephemeral`), so the several watchers of one
//! dead node share a slot.

use std::fmt::Write;

use crate::error::{FormatError, corrupt, len64};
use crate::members::{MEMBERS_PREFIX, check_base};

const KEY: &str = "verdicts key";
const RECORD: &str = "verdict times";

/// The most verdict times the register holds.
pub const MAX_VERDICTS: usize = 1024;

/// The key of the verdict register (`cluster/members/members-verdicts`).
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in
/// `/`.
pub fn verdicts_key(base: &str) -> Result<String, FormatError> {
    check_base(base).map_err(|_| corrupt(KEY, "a base is empty or ends in '/'"))?;
    // ALLOC: one key, the length of its parts.
    Ok([base, MEMBERS_PREFIX, "members-verdicts"].concat())
}

/// One recorded verdict: when, and about whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// Epoch milliseconds.
    pub at: u64,
    /// The node and process it was about, with no space or newline.
    pub who: String,
}

fn check_who(who: &str) -> Result<(), FormatError> {
    if who.is_empty() || who.len() > MAX_WHO_BYTES || who.bytes().any(|b| b <= b' ') {
        return Err(corrupt(
            RECORD,
            "who is short, with no space or control byte",
        ));
    }
    Ok(())
}

/// The longest `who`: a node id, a `#` and an ephemeral id.
pub const MAX_WHO_BYTES: usize = 160;

/// The bytes of a full register: [`MAX_VERDICTS`] lines of a 20-digit time, a
/// space and a [`MAX_WHO_BYTES`] name, with a newline between them.
pub const MAX_VERDICTS_BYTES: usize = 186_367;

/// Reads the verdicts, oldest first.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for bytes that are not UTF-8, a line that is not
/// a time and a name, times out of order, or more than [`MAX_VERDICTS`].
pub fn decode_verdicts(value: &[u8]) -> Result<Vec<Verdict>, FormatError> {
    let text = std::str::from_utf8(value).map_err(|_| corrupt(RECORD, "not UTF-8"))?;
    // ALLOC: one entry a recent verdict, at most MAX_VERDICTS.
    let mut out: Vec<Verdict> = Vec::new();
    for line in text.split('\n').filter(|l| !l.is_empty()) {
        let (time, who) = line
            .split_once(' ')
            .ok_or_else(|| corrupt(RECORD, "a line is a time, a space and a name"))?;
        let at = time
            .parse::<u64>()
            .map_err(|_| corrupt(RECORD, "a time is a number"))?;
        check_who(who)?;
        if out.last().is_some_and(|prev| prev.at > at) {
            return Err(corrupt(RECORD, "times are oldest first"));
        }
        if out.len() == MAX_VERDICTS {
            return Err(corrupt(RECORD, "more than the most verdicts"));
        }
        out.push(Verdict {
            at,
            who: who.to_owned(), // ALLOC: one name a verdict, at most MAX_WHO_BYTES.
        });
    }
    Ok(out)
}

/// Writes `verdicts` (oldest first) into the front of `buf`; returns its
/// length.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for times out of order, a bad name or more than
/// [`MAX_VERDICTS`]; [`FormatError::TooLarge`] when `buf` is short.
pub fn encode_verdicts(verdicts: &[Verdict], buf: &mut [u8]) -> Result<usize, FormatError> {
    if verdicts.len() > MAX_VERDICTS {
        return Err(corrupt(RECORD, "more than the most verdicts"));
    }
    if verdicts.windows(2).any(|w| w[0].at > w[1].at) {
        return Err(corrupt(RECORD, "times are oldest first"));
    }
    let mut text = String::new(); // ALLOC: the text of at most MAX_VERDICTS lines, written once.
    for (i, v) in verdicts.iter().enumerate() {
        check_who(&v.who)?;
        if i > 0 {
            text.push('\n');
        }
        // Writing to a String cannot fail.
        let _ = write!(text, "{} {}", v.at, v.who);
    }
    let bytes = text.as_bytes();
    let Some(room) = buf.get_mut(..bytes.len()) else {
        return Err(FormatError::TooLarge {
            what: RECORD,
            limit: len64(buf.len()),
            actual: len64(bytes.len()),
        });
    };
    room.copy_from_slice(bytes);
    Ok(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(at: u64, who: &str) -> Verdict {
        Verdict {
            at,
            who: who.to_owned(),
        }
    }

    #[test]
    fn the_key_sits_beside_the_members_index_and_a_bad_base_is_refused() {
        assert_eq!(
            verdicts_key("d/").unwrap(),
            "d/cluster/members/members-verdicts"
        );
        assert_eq!(
            verdicts_key("").unwrap(),
            "cluster/members/members-verdicts"
        );
        assert!(verdicts_key("d").is_err());
    }

    #[test]
    fn verdicts_round_trip_oldest_first_and_an_empty_register_is_none() {
        let mut buf = [0u8; 128];
        let all = [v(5, "n1#e1"), v(5, "n2#e2"), v(1_700_000_000_000, "n1#e9")];
        let n = encode_verdicts(&all, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"5 n1#e1\n5 n2#e2\n1700000000000 n1#e9");
        assert_eq!(decode_verdicts(&buf[..n]).unwrap(), all);
        assert_eq!(encode_verdicts(&[], &mut buf).unwrap(), 0);
        assert!(decode_verdicts(b"").unwrap().is_empty());
        assert_eq!(
            decode_verdicts(b"1 a\n\n2 b\n").unwrap().len(),
            2,
            "blank lines skipped"
        );
    }

    #[test]
    fn the_longest_name_is_taken_and_a_full_register_is_exactly_the_stated_size() {
        let who = "x".repeat(MAX_WHO_BYTES);
        let full: Vec<Verdict> = (0..MAX_VERDICTS).map(|_| v(u64::MAX, &who)).collect();
        let mut buf = vec![0u8; MAX_VERDICTS_BYTES];
        assert_eq!(
            encode_verdicts(&full, &mut buf).unwrap(),
            MAX_VERDICTS_BYTES
        );
        assert_eq!(decode_verdicts(&buf).unwrap().len(), MAX_VERDICTS);
        assert!(encode_verdicts(&full, &mut buf[..MAX_VERDICTS_BYTES - 1]).is_err());
    }

    #[test]
    fn disorder_garbage_a_short_buffer_and_too_many_are_refused() {
        let mut buf = [0u8; 12];
        assert!(encode_verdicts(&[v(2, "a"), v(1, "b")], &mut buf).is_err());
        assert!(matches!(
            encode_verdicts(&[v(1_000_000_000, "node#eph")], &mut buf),
            Err(FormatError::TooLarge { .. })
        ));
        assert!(encode_verdicts(&[v(1, "")], &mut buf).is_err(), "no name");
        assert!(
            encode_verdicts(&[v(1, "a b")], &mut buf).is_err(),
            "a space in a name"
        );
        assert!(encode_verdicts(&[v(1, &"x".repeat(MAX_WHO_BYTES + 1))], &mut [0u8; 512]).is_err());
        for bad in [&b"2 a\n1 b"[..], b"soon", b"-1 a", b"7", b"7 ", &[0xff]] {
            assert!(decode_verdicts(bad).is_err(), "{bad:?}");
        }
        let many: Vec<Verdict> = (0..=MAX_VERDICTS as u64).map(|i| v(i, "n#e")).collect();
        assert!(encode_verdicts(&many, &mut [0u8; 16384]).is_err());
        let text = many
            .iter()
            .map(|x| format!("{} {}", x.at, x.who))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(decode_verdicts(text.as_bytes()).is_err());
    }
}
