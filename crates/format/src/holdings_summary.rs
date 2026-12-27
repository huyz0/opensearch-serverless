//! The summary register of a node's holdings record (docs/specs/ebs-holdings,
//! AC-10): which of its chunks may name a shard, so a restarted process
//! reads those chunks alone instead of all [`HOLDINGS_CHUNKS`].
//!
//! New in the Rust node; the Java shell never reads it, and a node that
//! does not know it leaves it alone. Key
//! `{base}cluster/holdings/v2/<node id>/summary`, beside the owner register
//! and the chunks. The value is two lines: `writer <ephemeral id>`, the
//! process that last wrote it, then `chunks ` and 256 lowercase hex digits,
//! the 16 words of [`ChunkBits`] in order, each 16 digits, most significant
//! first: chunk `c` is bit `c % 64` of word `c / 64`.

use std::fmt::Write;

use crate::error::{FormatError, corrupt};
use crate::holdings::{HOLDINGS_CHUNKS, check_ephemeral, holdings_owner_key};

const WHAT: &str = "holdings summary";
const WRITER_LINE: &str = "writer ";
const CHUNKS_LINE: &str = "chunks ";

/// Words of a [`ChunkBits`].
pub const CHUNK_WORDS: usize = HOLDINGS_CHUNKS / 64;

/// Hex digits of a summary's bits.
const HEX_DIGITS: usize = CHUNK_WORDS * 16;

/// One bit a chunk of a record: set for a chunk that may name a shard.
pub type ChunkBits = [u64; CHUNK_WORDS];

/// The key of `node_id`'s summary register.
///
/// # Errors
///
/// As [`holdings_owner_key`].
pub fn holdings_summary_key(base: &str, node_id: &str) -> Result<String, FormatError> {
    let mut key = holdings_owner_key(base, node_id)?;
    key.truncate(key.len().saturating_sub("owner".len()));
    key.push_str("summary");
    Ok(key)
}

/// A summary register's value: `writer` and `bits`.
#[must_use]
pub fn encode_holdings_summary(writer: &str, bits: &ChunkBits) -> String {
    // ALLOC: one register value, under 400 bytes.
    let mut value = String::with_capacity(
        WRITER_LINE
            .len()
            .saturating_add(writer.len())
            .saturating_add(CHUNKS_LINE.len())
            .saturating_add(HEX_DIGITS)
            .saturating_add(2),
    );
    value.push_str(WRITER_LINE);
    value.push_str(writer);
    value.push('\n');
    value.push_str(CHUNKS_LINE);
    for word in bits {
        let _ = write!(value, "{word:016x}");
    }
    value.push('\n');
    value
}

/// Reads a summary register's value: its writer and bits.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for bytes that are not the two lines, a writer
/// [`check_ephemeral`] refuses, or bits that are not 256 lowercase hex digits.
pub fn decode_holdings_summary(bytes: &[u8]) -> Result<(&str, ChunkBits), FormatError> {
    let text = std::str::from_utf8(bytes).map_err(|_| corrupt(WHAT, "a summary is not UTF-8"))?;
    let (writer, rest) = text
        .strip_prefix(WRITER_LINE)
        .and_then(|t| t.split_once('\n'))
        .ok_or(corrupt(WHAT, "a summary starts with its writer"))?;
    check_ephemeral(writer)?;
    let hex = rest
        .strip_prefix(CHUNKS_LINE)
        .and_then(|t| t.strip_suffix('\n'))
        .filter(|h| h.len() == HEX_DIGITS)
        .filter(|h| {
            h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or(corrupt(
            WHAT,
            "a summary's chunks are 256 lowercase hex digits",
        ))?;
    let mut bits = [0u64; CHUNK_WORDS];
    for (word, at) in bits.iter_mut().zip((0..hex.len()).step_by(16)) {
        let digits = hex.get(at..at.saturating_add(16)).unwrap_or("");
        *word = u64::from_str_radix(digits, 16)
            .map_err(|_| corrupt(WHAT, "a summary's chunks are hex"))?;
    }
    Ok((writer, bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_beside_the_owner() {
        assert_eq!(
            holdings_summary_key("b/", "n1").unwrap(),
            "b/cluster/holdings/v2/n1/summary"
        );
        assert!(holdings_summary_key("b", "n1").is_err());
    }

    #[test]
    fn a_summary_round_trips_with_its_bits_pinned() {
        let mut bits = [0u64; CHUNK_WORDS];
        bits[0] = 1 | (1 << 63);
        bits[15] = 0xab;
        let value = encode_holdings_summary("e1", &bits);
        assert_eq!(
            value,
            format!(
                "writer e1\nchunks 8000000000000001{}00000000000000ab\n",
                "0".repeat(14 * 16)
            )
        );
        assert_eq!(
            decode_holdings_summary(value.as_bytes()).unwrap(),
            ("e1", bits)
        );
    }

    #[test]
    fn bad_summaries_are_refused() {
        let good = encode_holdings_summary("e1", &[0; CHUNK_WORDS]);
        for bad in [
            String::new(),
            good.replace("writer ", "owner "),
            good.replace("e1", "e 1"),
            good.replace("chunks ", "bits "),
            good.trim_end().to_owned(),
            good.replacen('0', "A", 1),
            good.replacen('0', "g", 1),
            good.replacen('0', "", 1),
            format!("{good}x"),
        ] {
            assert!(decode_holdings_summary(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(decode_holdings_summary(&[0xff]).is_err());
    }
}
