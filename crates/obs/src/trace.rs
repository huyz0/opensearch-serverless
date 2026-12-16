//! W3C trace context: trace and span ids and the `traceparent` header.

use std::fmt;

/// A 128-bit trace id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TraceId(pub [u8; 16]);

/// A 64-bit span id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SpanId(pub [u8; 8]);

fn hex(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    for b in bytes {
        write!(f, "{b:02x}")?;
    }
    Ok(())
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex(f, &self.0)
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex(f, &self.0)
    }
}

impl TraceId {
    /// A fresh random id, never all zero.
    pub fn generate() -> Self {
        let mut id = [0u8; 16];
        id[..8].copy_from_slice(&crate::ids::next_u64().to_be_bytes());
        id[8..].copy_from_slice(&crate::ids::next_u64().to_be_bytes());
        Self(id)
    }

    /// Parses 32 lowercase hex digits; all zero is refused.
    pub fn parse(text: &str) -> Option<Self> {
        let mut id = [0u8; 16];
        decode(text, &mut id)?;
        id.iter().any(|b| *b != 0).then_some(Self(id))
    }
}

impl SpanId {
    /// A fresh random id, never all zero.
    pub fn generate() -> Self {
        Self(crate::ids::next_u64().to_be_bytes())
    }

    /// Parses 16 lowercase hex digits; all zero is refused.
    pub fn parse(text: &str) -> Option<Self> {
        let mut id = [0u8; 8];
        decode(text, &mut id)?;
        id.iter().any(|b| *b != 0).then_some(Self(id))
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c.wrapping_sub(b'0')),
        b'a'..=b'f' => Some(c.wrapping_sub(b'a').wrapping_add(10)),
        _ => None,
    }
}

// ARITH: `out.len()` is 8 or 16, so doubling it cannot overflow.
#[allow(clippy::arithmetic_side_effects)]
/// Fills `out` from exactly `2 * out.len()` lowercase hex digits.
fn decode(text: &str, out: &mut [u8]) -> Option<()> {
    let bytes = text.as_bytes();
    if bytes.len() != out.len() * 2 {
        return None;
    }
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *slot = (nibble(*pair.first()?)? << 4).wrapping_add(nibble(*pair.get(1)?)?);
    }
    Some(())
}

/// A parsed `traceparent` header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Traceparent {
    /// The trace the request belongs to.
    pub trace_id: TraceId,
    /// The caller's span.
    pub parent_id: SpanId,
    /// The caller's sampled flag.
    pub sampled: bool,
}

impl Traceparent {
    /// Parses `00-<trace>-<parent>-<flags>`; a later version is read by its
    /// first four fields when a `-` follows them. Anything else is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let version = text.get(..2)?;
        if version == "ff" || !version.bytes().all(|c| nibble(c).is_some()) {
            return None;
        }
        // A shorter header fails the fixed-offset reads below.
        if version == "00" && bytes.len() != 55 {
            return None;
        }
        if bytes.len() > 55 && bytes.get(55) != Some(&b'-') {
            return None;
        }
        if bytes.get(2) != Some(&b'-')
            || bytes.get(35) != Some(&b'-')
            || bytes.get(52) != Some(&b'-')
        {
            return None;
        }
        let trace_id = TraceId::parse(text.get(3..35)?)?;
        let parent_id = SpanId::parse(text.get(36..52)?)?;
        let flags = u8::from_str_radix(text.get(53..55)?, 16).ok()?;
        text.get(53..55)?
            .bytes()
            .all(|c| nibble(c).is_some())
            .then_some(Self {
                trace_id,
                parent_id,
                sampled: flags & 1 == 1,
            })
    }
}

/// The length of a version-00 `traceparent`.
pub const TRACEPARENT_BYTES: usize = 55;

impl Traceparent {
    /// Writes the header value, ASCII, into `buf`: no allocation.
    // ARITH: offsets are constants of the fixed 55-byte layout.
    #[allow(clippy::arithmetic_side_effects)]
    pub fn write_into(&self, buf: &mut [u8; TRACEPARENT_BYTES]) {
        #[allow(clippy::arithmetic_side_effects)]
        fn put(buf: &mut [u8], at: usize, bytes: &[u8]) {
            const DIGITS: &[u8; 16] = b"0123456789abcdef";
            for (i, b) in bytes.iter().enumerate() {
                if let Some(slot) = buf.get_mut(at + i * 2..at + i * 2 + 2) {
                    slot.copy_from_slice(&[
                        DIGITS[usize::from(b >> 4)],
                        DIGITS[usize::from(b & 15)],
                    ]);
                }
            }
        }
        buf[..3].copy_from_slice(b"00-");
        put(buf, 3, &self.trace_id.0);
        buf[35] = b'-';
        put(buf, 36, &self.parent_id.0);
        buf[52] = b'-';
        put(buf, 53, &[u8::from(self.sampled)]);
    }
}

impl fmt::Display for Traceparent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let flags = u8::from(self.sampled);
        write!(f, "00-{}-{}-{flags:02x}", self.trace_id, self.parent_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[test]
    fn a_traceparent_round_trips() {
        let t = Traceparent::parse(GOOD).expect("parses");
        assert!(t.sampled);
        assert_eq!(t.trace_id.to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(t.parent_id.to_string(), "00f067aa0ba902b7");
        assert_eq!(t.to_string(), GOOD);
    }

    #[test]
    fn write_matches_display_without_allocating() {
        let t = Traceparent::parse(GOOD).expect("parses");
        let mut buf = [0u8; TRACEPARENT_BYTES];
        t.write_into(&mut buf);
        assert_eq!(std::str::from_utf8(&buf), Ok(GOOD));
        let unsampled = Traceparent {
            sampled: false,
            ..t
        };
        unsampled.write_into(&mut buf);
        assert_eq!(
            std::str::from_utf8(&buf),
            Ok(unsampled.to_string().as_str())
        );
    }

    #[test]
    fn the_sampled_flag_is_the_low_bit() {
        let t = Traceparent::parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00");
        assert!(!t.expect("parses").sampled);
        let t = Traceparent::parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03");
        assert!(t.expect("parses").sampled);
    }

    #[test]
    fn a_malformed_traceparent_is_ignored() {
        let zero_trace = "00-00000000000000000000000000000000-00f067aa0ba902b7-01";
        let zero_span = "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01";
        let upper = "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01";
        let version_ff = "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let long_v00 = format!("{GOOD}-extra");
        let bad_dash = "00_4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        for bad in [
            "",
            "00",
            "garbage",
            zero_trace,
            zero_span,
            upper,
            version_ff,
            &long_v00,
            bad_dash,
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-0g",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-0",
        ] {
            assert_eq!(Traceparent::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_later_version_is_read_by_its_first_fields() {
        let later = format!("01{}-future", &GOOD[2..]);
        assert!(Traceparent::parse(&later).is_some());
        let glued = format!("01{}future", &GOOD[2..]);
        assert_eq!(Traceparent::parse(&glued), None);
    }

    #[test]
    fn generated_ids_are_nonzero_and_differ() {
        let a = TraceId::generate();
        let b = TraceId::generate();
        assert_ne!(a, b);
        assert!(a.0.iter().any(|x| *x != 0));
        assert_ne!(SpanId::generate(), SpanId::generate());
    }

    #[test]
    fn non_ascii_text_does_not_panic() {
        assert_eq!(
            Traceparent::parse("00-é4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
            None
        );
    }
}
