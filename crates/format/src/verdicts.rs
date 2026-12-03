//! The register that counts death verdicts, so the cap on revokes a minute
//! holds across the cluster and not once for every observer.
//!
//! New in the Rust node; the Java shell never reads it. The key is under the
//! members prefix (`cluster/members/members-verdicts`) and holds the time of
//! each recent verdict as epoch milliseconds, oldest first, one a line.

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

/// Reads the verdict times, oldest first.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for bytes that are not UTF-8, a line that is not
/// a number, times out of order, or more than [`MAX_VERDICTS`].
pub fn decode_verdicts(value: &[u8]) -> Result<Vec<u64>, FormatError> {
    let text = std::str::from_utf8(value).map_err(|_| corrupt(RECORD, "not UTF-8"))?;
    // ALLOC: one time a recent verdict, at most MAX_VERDICTS.
    let mut times: Vec<u64> = Vec::new();
    for line in text.split('\n').filter(|l| !l.is_empty()) {
        let at = line
            .parse::<u64>()
            .map_err(|_| corrupt(RECORD, "a line is not a number"))?;
        if times.last().is_some_and(|prev| *prev > at) {
            return Err(corrupt(RECORD, "times are oldest first"));
        }
        if times.len() == MAX_VERDICTS {
            return Err(corrupt(RECORD, "more than the most verdicts"));
        }
        times.push(at); // ALLOC: as above.
    }
    Ok(times)
}

/// Writes `times` (oldest first) into the front of `buf`; returns its length.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for times out of order or more than
/// [`MAX_VERDICTS`]; [`FormatError::TooLarge`] when `buf` is short.
pub fn encode_verdicts(times: &[u64], buf: &mut [u8]) -> Result<usize, FormatError> {
    if times.len() > MAX_VERDICTS {
        return Err(corrupt(RECORD, "more than the most verdicts"));
    }
    if times.windows(2).any(|w| w[0] > w[1]) {
        return Err(corrupt(RECORD, "times are oldest first"));
    }
    // ALLOC: the text of at most MAX_VERDICTS times, written once.
    let text = times
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join("\n");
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
    fn times_round_trip_oldest_first_and_an_empty_register_is_no_verdicts() {
        let mut buf = [0u8; 64];
        let n = encode_verdicts(&[5, 5, 1_700_000_000_000], &mut buf).unwrap();
        assert_eq!(&buf[..n], b"5\n5\n1700000000000");
        assert_eq!(
            decode_verdicts(&buf[..n]).unwrap(),
            [5, 5, 1_700_000_000_000]
        );
        assert_eq!(encode_verdicts(&[], &mut buf).unwrap(), 0);
        assert!(decode_verdicts(b"").unwrap().is_empty());
        assert_eq!(
            decode_verdicts(b"1\n\n2\n").unwrap(),
            [1, 2],
            "blank lines skipped"
        );
    }

    #[test]
    fn disorder_garbage_a_short_buffer_and_too_many_are_refused() {
        let mut buf = [0u8; 4];
        assert!(encode_verdicts(&[2, 1], &mut buf).is_err());
        assert!(matches!(
            encode_verdicts(&[1_000_000_000], &mut buf),
            Err(FormatError::TooLarge { .. })
        ));
        assert!(decode_verdicts(b"2\n1").is_err());
        assert!(decode_verdicts(b"soon").is_err());
        assert!(decode_verdicts(b"-1").is_err());
        assert!(decode_verdicts(&[0xff]).is_err());
        let many: Vec<u64> = (0..=MAX_VERDICTS as u64).collect();
        assert!(encode_verdicts(&many, &mut [0u8; 8192]).is_err());
        let text = many
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(decode_verdicts(text.as_bytes()).is_err());
    }
}
