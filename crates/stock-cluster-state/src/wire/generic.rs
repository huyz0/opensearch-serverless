//! Generic values (`readGenericValue`, `writeGenericValue`): a type tag,
//! then the value. Maps in settings, index contexts and custom data travel
//! this way.
//!
//! Every tag is kept, so a value writes back to the bytes it was read from:
//! a list (7) and an object array (8) differ only in their tag, as do a
//! linked map (9) and a hash map (10), and the two zoned date-time tags
//! (13 and 23). A tag Java resolves through its pluggable registry
//! (`Writeable.WriteableRegistry`, such as 28 for a scripted average) is
//! refused by number.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::wire::{
    read_byte_array, read_double_bits, read_float_bits, read_short, vec_for, write_byte_array,
    write_double_bits, write_float_bits, write_short,
};

/// The deepest nesting of lists and maps read. Java's default
/// (`opensearch.stream.depth.max`) is 1,000; cluster state values nest a
/// few levels, so a deeper one is refused here though Java would read it.
pub const MAX_DEPTH: usize = 100;

const WHAT: &str = "a generic value";

/// A value of one of the stream's generic types.
///
/// Equality is Java's: a hash map (10) and a hash set (25) compare without
/// order; everything else, linked maps and sets included, in order.
#[derive(Debug, Clone)]
pub enum GenericValue {
    /// -1: null.
    Null,
    /// 0: a string.
    String(String),
    /// 1: an int.
    Int(i32),
    /// 2: a long.
    Long(i64),
    /// 3: a float, as its bits.
    Float(u32),
    /// 4: a double, as its bits.
    Double(u64),
    /// 5: a boolean.
    Bool(bool),
    /// 6: a byte array; 14, a bytes reference; 21, a `BytesRef`. The tag
    /// says which.
    Bytes {
        /// 6, 14 or 21.
        tag: u8,
        /// The bytes.
        bytes: Vec<u8>,
    },
    /// 7: a list; 8: an object array; 24: a linked set; 25: a hash set.
    Seq {
        /// 7, 8, 24 or 25.
        tag: u8,
        /// The items, in wire order.
        items: Vec<GenericValue>,
    },
    /// 9: a linked map; 10: a hash map. Keys are strings.
    Map {
        /// 9 or 10.
        tag: u8,
        /// The entries, in wire order.
        entries: Vec<(String, GenericValue)>,
    },
    /// 11: a byte.
    Byte(i8),
    /// 12: a date, epoch millis.
    Date(i64),
    /// 13 or 23: a zoned date-time, its zone id and epoch millis.
    ZonedDateTime {
        /// 13 or 23.
        tag: u8,
        /// The zone id.
        zone: String,
        /// Epoch millis.
        millis: i64,
    },
    /// 15: a text, its UTF-8 bytes.
    Text(Vec<u8>),
    /// 16: a short.
    Short(i16),
    /// 17: an int array.
    IntArray(Vec<i32>),
    /// 18: a long array.
    LongArray(Vec<i64>),
    /// 19: a float array, as bits.
    FloatArray(Vec<u32>),
    /// 20: a double array, as bits.
    DoubleArray(Vec<u64>),
    /// 26: a big integer, its decimal text.
    BigInteger(String),
    /// 27: a semver range, its text.
    SemverRange(String),
}

impl GenericValue {
    /// The string, when this is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    /// Reads one value.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`StateError::Unsupported`] for a tag this
    /// reader does not decode; malformed past [`MAX_DEPTH`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        read_at(input, 0)
    }

    /// Writes this value.
    ///
    /// # Errors
    ///
    /// As the stream writes; malformed for a tag its variant cannot carry.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        match self {
            Self::Null => out.byte(0xff)?,
            Self::String(s) => {
                out.byte(0)?;
                out.string(s)?;
            }
            Self::Int(v) => {
                out.byte(1)?;
                out.int(*v)?;
            }
            Self::Long(v) => {
                out.byte(2)?;
                out.long(*v)?;
            }
            Self::Float(bits) => {
                out.byte(3)?;
                write_float_bits(out, *bits)?;
            }
            Self::Double(bits) => {
                out.byte(4)?;
                write_double_bits(out, *bits)?;
            }
            Self::Bool(v) => {
                out.byte(5)?;
                out.bool(*v)?;
            }
            Self::Bytes { tag, bytes } => {
                check_tag(*tag, &[6, 14, 21])?;
                out.byte(*tag)?;
                write_byte_array(out, bytes)?;
            }
            Self::Seq { tag, items } => {
                check_tag(*tag, &[7, 8, 24, 25])?;
                out.byte(*tag)?;
                out.count(items.len())?;
                for item in items {
                    item.write(out)?;
                }
            }
            Self::Map { tag, entries } => {
                check_tag(*tag, &[9, 10])?;
                out.byte(*tag)?;
                write_entries(out, entries)?;
            }
            Self::Byte(v) => {
                out.byte(11)?;
                out.byte(u8::from_ne_bytes(v.to_ne_bytes()))?;
            }
            Self::Date(v) => {
                out.byte(12)?;
                out.long(*v)?;
            }
            Self::ZonedDateTime { tag, zone, millis } => {
                check_tag(*tag, &[13, 23])?;
                out.byte(*tag)?;
                out.string(zone)?;
                out.long(*millis)?;
            }
            Self::Text(bytes) => {
                out.byte(15)?;
                let len = i32::try_from(bytes.len())
                    .map_err(|_| StateError::malformed(WHAT, "a text past 2 GiB"))?;
                out.int(len)?;
                out.bytes(bytes)?;
            }
            Self::Short(v) => {
                out.byte(16)?;
                write_short(out, *v)?;
            }
            Self::IntArray(v) => {
                out.byte(17)?;
                out.count(v.len())?;
                for x in v {
                    out.int(*x)?;
                }
            }
            Self::LongArray(v) => {
                out.byte(18)?;
                out.count(v.len())?;
                for x in v {
                    out.long(*x)?;
                }
            }
            Self::FloatArray(v) => {
                out.byte(19)?;
                out.count(v.len())?;
                for x in v {
                    write_float_bits(out, *x)?;
                }
            }
            Self::DoubleArray(v) => {
                out.byte(20)?;
                out.count(v.len())?;
                for x in v {
                    write_double_bits(out, *x)?;
                }
            }
            Self::BigInteger(s) => {
                out.byte(26)?;
                out.string(s)?;
            }
            Self::SemverRange(s) => {
                out.byte(27)?;
                out.string(s)?;
            }
        }
        Ok(())
    }
}

impl PartialEq for GenericValue {
    fn eq(&self, other: &Self) -> bool {
        use GenericValue as G;
        match (self, other) {
            (
                G::Map {
                    tag: 10,
                    entries: a,
                },
                G::Map {
                    tag: 10,
                    entries: b,
                },
            ) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.iter().any(|(bk, bv)| bk == k && bv == v))
            }
            (G::Seq { tag: 25, items: a }, G::Seq { tag: 25, items: b }) => {
                a.len() == b.len()
                    && a.iter().all(|x| b.contains(x))
                    && b.iter().all(|x| a.contains(x))
            }
            (
                G::Map {
                    tag: ta,
                    entries: a,
                },
                G::Map {
                    tag: tb,
                    entries: b,
                },
            ) => ta == tb && a == b,
            (G::Seq { tag: ta, items: a }, G::Seq { tag: tb, items: b }) => ta == tb && a == b,
            (G::Null, G::Null) => true,
            (G::String(a), G::String(b)) | (G::BigInteger(a), G::BigInteger(b)) => a == b,
            (G::SemverRange(a), G::SemverRange(b)) => a == b,
            (G::Int(a), G::Int(b)) => a == b,
            (G::Long(a), G::Long(b)) | (G::Date(a), G::Date(b)) => a == b,
            (G::Float(a), G::Float(b)) => a == b,
            (G::Double(a), G::Double(b)) => a == b,
            (G::Bool(a), G::Bool(b)) => a == b,
            (G::Bytes { tag: ta, bytes: a }, G::Bytes { tag: tb, bytes: b }) => ta == tb && a == b,
            (G::Byte(a), G::Byte(b)) => a == b,
            (
                G::ZonedDateTime {
                    tag: ta,
                    zone: za,
                    millis: ma,
                },
                G::ZonedDateTime {
                    tag: tb,
                    zone: zb,
                    millis: mb,
                },
            ) => ta == tb && za == zb && ma == mb,
            (G::Text(a), G::Text(b)) => a == b,
            (G::Short(a), G::Short(b)) => a == b,
            (G::IntArray(a), G::IntArray(b)) => a == b,
            (G::LongArray(a), G::LongArray(b)) => a == b,
            (G::FloatArray(a), G::FloatArray(b)) => a == b,
            (G::DoubleArray(a), G::DoubleArray(b)) => a == b,
            _ => false,
        }
    }
}

/// `readMap()`: a generic value that must be a map or null. Returns the
/// value as read, so its tag writes back.
///
/// # Errors
///
/// As [`GenericValue::read`]; malformed when the value is not a map.
pub fn read_map(input: &mut Input<'_>) -> Result<GenericValue, StateError> {
    let value = GenericValue::read(input)?;
    match value {
        GenericValue::Map { .. } | GenericValue::Null => Ok(value),
        _ => Err(StateError::malformed(WHAT, "a map was expected")),
    }
}

fn write_entries(
    out: &mut Output<'_>,
    entries: &[(String, GenericValue)],
) -> Result<(), StateError> {
    out.count(entries.len())?;
    for (key, value) in entries {
        out.string(key)?;
        value.write(out)?;
    }
    Ok(())
}

fn check_tag(tag: u8, allowed: &[u8]) -> Result<(), StateError> {
    if allowed.contains(&tag) {
        Ok(())
    } else {
        Err(StateError::malformed(
            WHAT,
            "a tag its variant does not carry",
        ))
    }
}

fn read_at(input: &mut Input<'_>, depth: usize) -> Result<GenericValue, StateError> {
    if depth > MAX_DEPTH {
        return Err(StateError::malformed(WHAT, "nested too deep"));
    }
    let tag = input.byte(WHAT)?;
    let next = depth.saturating_add(1);
    Ok(match tag {
        0xff => GenericValue::Null,
        0 => GenericValue::String(input.string(WHAT)?),
        1 => GenericValue::Int(input.int(WHAT)?),
        2 => GenericValue::Long(input.long(WHAT)?),
        3 => GenericValue::Float(read_float_bits(input, WHAT)?),
        4 => GenericValue::Double(read_double_bits(input, WHAT)?),
        5 => GenericValue::Bool(input.bool(WHAT)?),
        6 | 14 | 21 => GenericValue::Bytes {
            tag,
            bytes: read_byte_array(input, WHAT)?,
        },
        7 | 8 | 24 | 25 => {
            // An item is at least its tag byte.
            let count = input.count(1, WHAT)?;
            let mut items = vec_for(count);
            for _ in 0..count {
                items.push(read_at(input, next)?);
            }
            GenericValue::Seq { tag, items }
        }
        9 | 10 => {
            // An entry is at least a key's length byte and a tag byte.
            let count = input.count(2, WHAT)?;
            let mut entries = vec_for(count);
            for _ in 0..count {
                let key = input.string(WHAT)?;
                entries.push((key, read_at(input, next)?));
            }
            GenericValue::Map { tag, entries }
        }
        11 => GenericValue::Byte(i8::from_ne_bytes([input.byte(WHAT)?])),
        12 => GenericValue::Date(input.long(WHAT)?),
        13 | 23 => GenericValue::ZonedDateTime {
            tag,
            zone: input.string(WHAT)?,
            millis: input.long(WHAT)?,
        },
        15 => {
            let len = usize::try_from(input.int(WHAT)?)
                .map_err(|_| StateError::malformed(WHAT, "a text's length is not negative"))?;
            // ALLOC: at most the remaining input (checked by `take`).
            GenericValue::Text(input.take(len, WHAT)?.to_vec())
        }
        16 => GenericValue::Short(read_short(input, WHAT)?),
        17 => GenericValue::IntArray(fixed(input, 4, |i| Ok(i.int(WHAT)?))?),
        18 => GenericValue::LongArray(fixed(input, 8, |i| Ok(i.long(WHAT)?))?),
        19 => GenericValue::FloatArray(fixed(input, 4, |i| read_float_bits(i, WHAT))?),
        20 => GenericValue::DoubleArray(fixed(input, 8, |i| read_double_bits(i, WHAT))?),
        26 => GenericValue::BigInteger(input.string(WHAT)?),
        27 => GenericValue::SemverRange(input.string(WHAT)?),
        other => return Err(StateError::unsupported(WHAT, format!("type {other}"))),
    })
}

fn fixed<T>(
    input: &mut Input<'_>,
    width: usize,
    mut read: impl FnMut(&mut Input<'_>) -> Result<T, StateError>,
) -> Result<Vec<T>, StateError> {
    let count = input.count(width, WHAT)?;
    let mut items = vec_for(count);
    for _ in 0..count {
        items.push(read(input)?);
    }
    Ok(items)
}

#[cfg(test)]
#[path = "generic_tests.rs"]
mod tests;
