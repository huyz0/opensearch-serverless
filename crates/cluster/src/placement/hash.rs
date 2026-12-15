//! The two string hashes placement agrees on with the Java: OpenSearch's
//! `Murmur3HashFunction.hash(String)` (Lucene's 32-bit murmur3 over each
//! UTF-16 unit as two little-endian bytes, seed 0), and Java's
//! `String.hashCode`. Both take a key in parts, so `node/index#shard` is
//! hashed without being built.

/// A shard of an index, as placement keys it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardKey<'a> {
    /// The index name.
    pub index: &'a str,
    /// The shard number.
    pub shard: i32,
}

impl<'a> ShardKey<'a> {
    /// The shard `shard` of `index`.
    pub fn new(index: &'a str, shard: i32) -> Self {
        Self { index, shard }
    }
}

/// Java's `Integer.toString` of `n`, into `buf`; the digits it wrote.
pub(crate) fn decimal(n: i32, buf: &mut [u8; 11]) -> &str {
    let mut at = buf.len();
    let mut rest = n.unsigned_abs();
    loop {
        at = at.saturating_sub(1);
        // A digit is below 10, so the cast cannot lose anything.
        buf[at] = b'0'.saturating_add(u8::try_from(rest % 10).unwrap_or(0));
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if n < 0 {
        at = at.saturating_sub(1);
        buf[at] = b'-';
    }
    std::str::from_utf8(&buf[at..]).unwrap_or_default()
}

pub use oss_blob::murmur3;

/// Java's `String.hashCode` of `parts` joined.
pub fn java_hash_code(parts: &[&str]) -> i32 {
    parts
        .iter()
        .flat_map(|p| p.encode_utf16())
        .fold(0i32, |h, unit| {
            h.wrapping_mul(31).wrapping_add(i32::from(unit))
        })
}

#[cfg(test)]
mod tests {
    use super::decimal;

    #[test]
    fn decimal_is_javas_integer_to_string() {
        let mut buf = [0u8; 11];
        for (n, s) in [
            (0, "0"),
            (7, "7"),
            (41, "41"),
            (-5, "-5"),
            (i32::MAX, "2147483647"),
            (i32::MIN, "-2147483648"),
        ] {
            assert_eq!(decimal(n, &mut buf), s);
        }
    }
}
