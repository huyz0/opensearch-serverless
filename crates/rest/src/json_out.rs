//! Writing JSON text: escaped strings and OpenSearch's byte-size strings.
//!
//! Strings are escaped the way Jackson's default generator escapes them: `"`,
//! `\` and the control characters below U+0020; everything else, `/` and
//! non-ASCII included, is written as is. Byte sizes follow
//! `org.opensearch.core.common.unit.ByteSizeValue#toString` at
//! huyz0/OpenSearch@49f238ed.

use std::io::{self, Write};

/// Writes `s` as a quoted, escaped JSON string.
pub fn write_str(out: &mut dyn Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut start = 0;
    while let Some(i) = next_escape(bytes, start) {
        let escape: &[u8] = match bytes[i] {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x08 => b"\\b",
            0x0c => b"\\f",
            _ => b"",
        };
        out.write_all(&bytes[start..i])?;
        if escape.is_empty() {
            out.write_all(&unicode_escape(bytes[i]))?;
        } else {
            out.write_all(escape)?;
        }
        // ARITH: `i` indexes `bytes`, so `i + 1` is at most its length.
        #[allow(clippy::arithmetic_side_effects)]
        {
            start = i + 1;
        }
    }
    out.write_all(&bytes[start..])?;
    out.write_all(b"\"")
}

/// Whether a byte is one `write_str` escapes: `"`, `\` or below U+0020.
const fn needs_escape(b: u8) -> bool {
    b < 0x20 || b == b'"' || b == b'\\'
}

/// The index of the first byte at or after `from` that needs an escape.
fn next_escape(bytes: &[u8], from: usize) -> Option<usize> {
    let at = skip_clean_words(bytes, from);
    bytes
        .get(at..)?
        .iter()
        .position(|&b| needs_escape(b))
        .map(|p| p.saturating_add(at))
}

/// Whether any of the eight bytes of `w` needs an escape (SWAR, safe code):
/// below 0x20, or equal to `"` or `\`. Exact for the any-byte question.
fn word_needs_escape(w: u64) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let below = w.wrapping_sub(ONES.wrapping_mul(0x20)) & !w;
    let quote = w ^ ONES.wrapping_mul(u64::from(b'"'));
    let slash = w ^ ONES.wrapping_mul(u64::from(b'\\'));
    let hit = below | (quote.wrapping_sub(ONES) & !quote) | (slash.wrapping_sub(ONES) & !slash);
    hit & HIGH != 0
}

/// The index reached from `from` by skipping whole eight-byte words with no
/// byte needing an escape, while at least sixteen bytes remain (a short
/// remainder is cheaper byte by byte than set up for a word).
fn skip_clean_words(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while let Some(chunk) = bytes
        .get(at..)
        .filter(|r| r.len() >= 16)
        .and_then(|r| r.first_chunk::<8>())
    {
        if word_needs_escape(u64::from_le_bytes(*chunk)) {
            break;
        }
        at = at.saturating_add(8);
    }
    at
}

/// `\u00XX` for a control byte.
fn unicode_escape(b: u8) -> [u8; 6] {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    [
        b'\\',
        b'u',
        b'0',
        b'0',
        HEX[usize::from(b >> 4)],
        HEX[usize::from(b & 0xf)],
    ]
}

/// `ByteSizeValue#toString`: the largest unit not above the value, with the
/// first decimal truncated, not rounded (`Strings.format1Decimals`), and the
/// decimal dropped when it is zero: `512b`, `1kb`, `1.5mb`.
pub(crate) fn write_byte_size(out: &mut dyn Write, bytes: u64) -> io::Result<()> {
    const UNITS: [(u32, &str); 5] = [(50, "pb"), (40, "tb"), (30, "gb"), (20, "mb"), (10, "kb")];
    let Some(&(shift, suffix)) = UNITS.iter().find(|(shift, _)| bytes >> shift > 0) else {
        return write!(out, "{bytes}b");
    };
    // Integer arithmetic gives the same digits as Java's double division
    // followed by truncation, except where the double rounds up into the next
    // tenth; that needs a fraction within 2^-52 of the boundary, which an
    // integer byte count at these magnitudes never reaches below 2^53 bytes.
    let whole = bytes >> shift;
    let rem = bytes & ((1u64 << shift).wrapping_sub(1));
    let tenth = (u128::from(rem).wrapping_mul(10)) >> shift;
    if tenth == 0 {
        write!(out, "{whole}{suffix}")
    } else {
        write!(out, "{whole}.{tenth}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(f: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> String {
        let mut out = Vec::new();
        f(&mut out).expect("vec writes never fail");
        String::from_utf8(out).expect("utf-8")
    }

    /// `cargo test -p oss-rest --release --lib write_str_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "timing only"]
    fn write_str_bench() {
        for len in [12usize, 40, 200, 4096] {
            let text: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
            let dirty = format!("{}\n{}", &text[..len / 2], &text[len / 2..]);
            for (name, t) in [("clean", &text), ("one escape", &dirty)] {
                let mut out = Vec::with_capacity(len * 2 + 16);
                let n = 2_000_000 / (len / 8 + 1);
                let start = std::time::Instant::now();
                for _ in 0..n {
                    out.clear();
                    write_str(&mut out, std::hint::black_box(t)).expect("writes");
                }
                let ns = start.elapsed().as_nanos() as f64 / n as f64;
                println!("len={len} {name}: {ns:.1} ns, {:.2} B/ns", len as f64 / ns);
            }
        }
    }

    #[test]
    fn the_word_scan_finds_every_escape_at_every_offset() {
        let specials = [b'"', b'\\', 0, 0x1f, b'\n', 0x7f, 0x80, 0xff, b'a', b' '];
        for len in 0..40usize {
            for pos in 0..len {
                for &sp in &specials {
                    let mut v = vec![b'x'; len];
                    v[pos] = sp;
                    for from in 0..=len {
                        let want = v[from..]
                            .iter()
                            .position(|&b| needs_escape(b))
                            .map(|p| p + from);
                        assert_eq!(next_escape(&v, from), want, "{len} {pos} {sp} {from}");
                    }
                }
            }
        }
    }

    /// The word skip, checked against the byte rule: it stops at the first
    /// word holding an escape, never earlier, and never skips with under
    /// sixteen bytes left.
    #[test]
    fn the_word_skip_stops_exactly_at_a_word_with_an_escape() {
        let model = |v: &[u8], from: usize| {
            let mut at = from;
            while v.len() - at >= 16 && !v[at..at + 8].iter().any(|&b| needs_escape(b)) {
                at += 8;
            }
            at
        };
        let bytes = [
            0x00, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x5b, 0x5c, 0x5d, 0x7f, 0x80, 0xa2, 0xdc, 0xff,
            b'a',
        ];
        for len in 0..48usize {
            for pos in 0..len {
                for &sp in &bytes {
                    let mut v = vec![b'x'; len];
                    v[pos] = sp;
                    for from in 0..=len {
                        assert_eq!(
                            skip_clean_words(&v, from),
                            model(&v, from),
                            "{len} {pos} {sp} {from}"
                        );
                    }
                }
            }
        }
        // Mixed words from a small generator, every byte value in play.
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let v: Vec<u8> = x.to_le_bytes().iter().chain(&[b'x'; 16]).copied().collect();
            assert_eq!(skip_clean_words(&v, 0), model(&v, 0), "{x:x}");
        }
        for b in 0..=255u8 {
            assert_eq!(
                word_needs_escape(u64::from_le_bytes([
                    b'x', b'x', b'x', b, b'x', b'x', b'x', b'x'
                ])),
                needs_escape(b)
            );
        }
    }

    #[test]
    fn strings_escape_quotes_backslashes_and_controls_only() {
        assert_eq!(s(|o| write_str(o, "plain")), "\"plain\"");
        assert_eq!(
            s(|o| write_str(o, "a\"b\\c/d\n\r\t\u{8}\u{c}\u{1}\u{1f}é")),
            "\"a\\\"b\\\\c/d\\n\\r\\t\\b\\f\\u0001\\u001Fé\""
        );
        assert_eq!(s(|o| write_str(o, "")), "\"\"");
    }

    #[test]
    fn escaped_strings_parse_back_to_the_original() {
        let original = "x\u{0}\u{7f}\"\\\u{10ffff}";
        let text = s(|o| write_str(o, original));
        let back: String = serde_json::from_str(&text).expect("valid json");
        assert_eq!(back, original);
    }

    #[test]
    fn byte_sizes_match_opensearch() {
        let cases = [
            (0, "0b"),
            (1023, "1023b"),
            (1024, "1kb"),
            (1536, "1.5kb"),
            (1024 * 1024 - 1, "1023.9kb"),
            (1 << 20, "1mb"),
            (100 << 20, "100mb"),
            ((1 << 30) + (1 << 29), "1.5gb"),
            (1 << 40, "1tb"),
            (3 << 49, "1.5pb"),
        ];
        for (bytes, want) in cases {
            assert_eq!(s(|o| write_byte_size(o, bytes)), want, "{bytes}");
        }
    }
}
