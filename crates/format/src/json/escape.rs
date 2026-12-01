//! Escaping a string as Jackson's `writeString` does, two passes over the
//! text: one counting what the escapes add (it vectorises), one writing into
//! a buffer of exactly that size.

/// What a byte becomes: `0` itself, `LONG` for `\u00XX`, else the character
/// after the backslash.
const LONG: u8 = 1;

const fn table() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut b = 0;
    while b < 0x20 {
        t[b] = LONG;
        b = b.wrapping_add(1);
    }
    t[b'"' as usize] = b'"';
    t[b'\\' as usize] = b'\\';
    t[0x08] = b'b';
    t[b'\t' as usize] = b't';
    t[b'\n' as usize] = b'n';
    t[0x0c] = b'f';
    t[b'\r' as usize] = b'r';
    t
}

static ESCAPE: [u8; 256] = table();
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Bytes the escapes add to `text`: one for a quote, a backslash or a short
/// control, five for any other control.
pub(super) fn extra_len(text: &[u8]) -> usize {
    let mut extra = 0usize;
    // A chunk of at most 255 keeps each lane's count inside a byte.
    for chunk in text.chunks(255) {
        let mut special = 0u8;
        let mut control = 0u8;
        for &b in chunk {
            special = special.wrapping_add(u8::from((b == b'"') | (b == b'\\') | (b < 0x20)));
            control = control.wrapping_add(u8::from(b < 0x20));
        }
        extra = extra.wrapping_add(usize::from(special));
        if control != 0 {
            // Rare: a control byte is written as six, or two, bytes.
            for &b in chunk {
                if b < 0x20 && ESCAPE[usize::from(b)] == LONG {
                    extra = extra.wrapping_add(4);
                }
            }
        }
    }
    extra
}

/// Whether any byte of the eight is a quote, a backslash or a control.
fn any_special(word: u64) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = ONES << 7;
    let has_zero = |v: u64| v.wrapping_sub(ONES) & !v & HIGH;
    let below_0x20 = word.wrapping_sub(ONES * 0x20) & !word & HIGH;
    (has_zero(word ^ (ONES * u64::from(b'"')))
        | has_zero(word ^ (ONES * u64::from(b'\\')))
        | below_0x20)
        != 0
}

/// Writes one byte's escape or itself at `at`, returning the new position.
fn put(dst: &mut [u8], at: usize, b: u8) -> usize {
    let e = ESCAPE[usize::from(b)];
    if e == 0 {
        dst[at] = b;
        at.wrapping_add(1)
    } else if e == LONG {
        let six = [
            b'\\',
            b'u',
            b'0',
            b'0',
            HEX[usize::from(b >> 4)],
            HEX[usize::from(b & 15)],
        ];
        dst[at..at.wrapping_add(6)].copy_from_slice(&six);
        at.wrapping_add(6)
    } else {
        dst[at] = b'\\';
        dst[at.wrapping_add(1)] = e;
        at.wrapping_add(2)
    }
}

/// Writes `text` escaped at the start of `dst`, returning the length
/// written. `dst` must hold `text.len().wrapping_add(extra_len(text))` bytes.
pub(super) fn write(dst: &mut [u8], text: &[u8]) -> usize {
    let mut at = 0usize;
    let mut words = text.chunks_exact(8);
    for word in &mut words {
        let clean = <[u8; 8]>::try_from(word).is_ok_and(|w| !any_special(u64::from_le_bytes(w)));
        if clean {
            dst[at..at.wrapping_add(8)].copy_from_slice(word);
            at = at.wrapping_add(8);
        } else {
            for &b in word {
                at = put(dst, at, b);
            }
        }
    }
    for &b in words.remainder() {
        at = put(dst, at, b);
    }
    at
}

/// The index of the first quote, backslash or control byte at or after
/// `from`, or the length when there is none: where a plain run of a JSON
/// string ends.
pub(super) fn plain_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from.min(bytes.len());
    let mut words = bytes.get(at..).unwrap_or_default().chunks_exact(8);
    for word in &mut words {
        let clean = <[u8; 8]>::try_from(word).is_ok_and(|w| !any_special(u64::from_le_bytes(w)));
        if !clean {
            break;
        }
        at = at.wrapping_add(8);
    }
    while let Some(&b) = bytes.get(at) {
        if b == b'"' || b == b'\\' || b < 0x20 {
            break;
        }
        at = at.wrapping_add(1);
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference: what the shell's Jackson writes, byte at a time.
    fn reference(text: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &b in text {
            match b {
                b'"' => out.extend_from_slice(b"\\\""),
                b'\\' => out.extend_from_slice(b"\\\\"),
                0x08 => out.extend_from_slice(b"\\b"),
                b'\t' => out.extend_from_slice(b"\\t"),
                b'\n' => out.extend_from_slice(b"\\n"),
                0x0c => out.extend_from_slice(b"\\f"),
                b'\r' => out.extend_from_slice(b"\\r"),
                0..=0x1f => out.extend_from_slice(format!("\\u{b:04X}").as_bytes()),
                _ => out.push(b),
            }
        }
        out
    }

    fn check(text: &[u8]) {
        let want = reference(text);
        assert_eq!(
            text.len().wrapping_add(extra_len(text)),
            want.len(),
            "{text:?}"
        );
        let mut dst = vec![0u8; want.len()];
        assert_eq!(write(&mut dst, text), want.len());
        assert_eq!(dst, want, "{text:?}");
    }

    #[test]
    fn every_byte_alone_and_in_company() {
        for b in 0u8..=127 {
            check(&[b]);
            check(&[b'a', b, b'z']);
        }
        let all: Vec<u8> = (0u8..=127).collect();
        check(&all);
    }

    #[test]
    fn a_byte_at_every_place_of_a_word_window() {
        for b in 0u8..=255 {
            for place in 0..17 {
                let mut text = vec![b'k'; 17];
                text[place] = b;
                check(&text);
                let mut high = vec![0xC3; 17];
                high[place] = b;
                check(&high);
            }
        }
    }

    #[test]
    fn counts_hold_across_the_chunk_boundary() {
        for len in [0usize, 1, 254, 255, 256, 509, 510, 511, 600] {
            check(&vec![b'"'; len]);
            check(&vec![0x01; len]);
            check(&vec![b'\n'; len]);
            check(&vec![b'x'; len]);
        }
    }

    #[test]
    fn plain_end_finds_the_first_special_byte() {
        for b in 0u8..=255 {
            let special = b == b'"' || b == b'\\' || b < 0x20;
            for place in 0..20 {
                let mut text = vec![b'k'; 20];
                text[place] = b;
                let want = if special { place } else { 20 };
                assert_eq!(plain_end(&text, 0), want, "{b} at {place}");
                assert_eq!(plain_end(&text, place), want.max(place), "{b} from {place}");
            }
        }
        assert_eq!(plain_end(b"abc", 9), 3);
        assert_eq!(plain_end(b"", 0), 0);
    }

    #[test]
    fn utf8_passes_through() {
        check("héllo \u{1F600} wörld \"q\"".as_bytes());
    }
}
