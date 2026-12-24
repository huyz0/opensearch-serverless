//! Values of unspecified type: `StreamInput.readGenericValue` and
//! `StreamOutput.writeGenericValue`.
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/common/io/stream/StreamInput.java`
//! at 3.10.0. Document fields, script params, sort values and aggregation
//! metadata travel this way. Each value keeps the type byte it was read
//! with (an ordered or a hash map, a list or an array), so a decoded value
//! re-encodes to the same bytes. Every id stock 3.10.0 reads is ported,
//! including the two server registers in `WriteableRegistry` (22, a geo
//! point, and 28, a scripted average); any other id is refused by number.
//! As Java's `floatToIntBits` does, any NaN is written as the one canonical
//! NaN.

use oss_transport::stream::{Input, Output};

use crate::Error;

/// How deep values may nest. Stock allows 1,000
/// (`MAX_DESERIALIZATION_DEPTH`); a recursive reader that deep overflows a
/// worker thread's stack, so deeper values are refused here. Fields, params
/// and sort values nest a few levels in practice.
pub const MAX_DEPTH: usize = 64;

/// A generic value.
#[derive(Debug, Clone, PartialEq)]
pub enum GenericValue {
    /// Type -1.
    Null,
    /// Type 0.
    String(String),
    /// Type 1.
    Int(i32),
    /// Type 2.
    Long(i64),
    /// Type 3.
    Float(f32),
    /// Type 4.
    Double(f64),
    /// Type 5.
    Bool(bool),
    /// Type 6: a `byte[]`.
    ByteArray(Vec<u8>),
    /// Type 7, a `List`.
    List(Vec<GenericValue>),
    /// Type 8, an `Object[]`.
    Array(Vec<GenericValue>),
    /// Type 9 (`LinkedHashMap`, ordered true) or 10 (any other map), in
    /// the order written.
    Map {
        /// Whether it was written as an ordered map (type 9).
        ordered: bool,
        /// The entries as written.
        entries: Vec<(String, GenericValue)>,
    },
    /// Type 11.
    Byte(i8),
    /// Type 12: a `Date` as epoch milliseconds.
    Date(i64),
    /// Type 13 or 23: a `ZonedDateTime` as a zone id and epoch
    /// milliseconds.
    ZonedDateTime {
        /// The type byte it was written with, 13 or 23.
        tag: u8,
        /// The zone id, such as `UTC` or `Europe/Paris`.
        zone: String,
        /// Epoch milliseconds.
        millis: i64,
    },
    /// Type 14: a `BytesReference`.
    BytesReference(Vec<u8>),
    /// Type 15: a `Text`, its UTF-8 bytes.
    Text(Vec<u8>),
    /// Type 16.
    Short(i16),
    /// Type 17.
    IntArray(Vec<i32>),
    /// Type 18.
    LongArray(Vec<i64>),
    /// Type 19.
    FloatArray(Vec<f32>),
    /// Type 20.
    DoubleArray(Vec<f64>),
    /// Type 21: a Lucene `BytesRef`.
    BytesRef(Vec<u8>),
    /// Type 24 (`LinkedHashSet`, ordered true) or 25 (`HashSet`).
    Set {
        /// Whether it was written as an ordered set (type 24).
        ordered: bool,
        /// The items as written.
        items: Vec<GenericValue>,
    },
    /// Type 26: a `BigInteger` as its decimal string.
    BigInteger(String),
    /// Type 27: a `SemverRange` as its string form.
    SemverRange(String),
    /// Type 22, registered by `Streamables`: a `GeoPoint`.
    GeoPoint {
        /// Latitude.
        lat: f64,
        /// Longitude.
        lon: f64,
    },
    /// Type 28, registered by `Streamables`: a `ScriptedAvg`.
    ScriptedAvg {
        /// The sum.
        sum: f64,
        /// The count.
        count: i64,
    },
}

impl GenericValue {
    /// `readGenericValue`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a type id this crate does not read;
    /// a wire error for bytes that break the encoding or nest past [`MAX_DEPTH`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        read_at(input, 0)
    }

    /// `writeGenericValue`, with the type byte the value was read with.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::Null => out.byte(0xff)?,
            Self::String(value) => {
                out.byte(0)?;
                out.string(value)?;
            }
            Self::Int(value) => {
                out.byte(1)?;
                out.int(*value)?;
            }
            Self::Long(value) => {
                out.byte(2)?;
                out.long(*value)?;
            }
            Self::Float(value) => {
                out.byte(3)?;
                write_float(out, *value)?;
            }
            Self::Double(value) => {
                out.byte(4)?;
                write_double(out, *value)?;
            }
            Self::Bool(value) => {
                out.byte(5)?;
                out.bool(*value)?;
            }
            Self::ByteArray(bytes) => tagged_bytes(out, 6, bytes)?,
            Self::List(items) => tagged_values(out, 7, items)?,
            Self::Array(items) => tagged_values(out, 8, items)?,
            Self::Map { ordered, entries } => {
                out.byte(if *ordered { 9 } else { 10 })?;
                out.count(entries.len())?;
                for (key, value) in entries {
                    out.string(key)?;
                    value.write(out)?;
                }
            }
            Self::Byte(value) => {
                out.byte(11)?;
                out.byte(value.to_be_bytes()[0])?;
            }
            Self::Date(millis) => {
                out.byte(12)?;
                out.long(*millis)?;
            }
            Self::ZonedDateTime { tag, zone, millis } => {
                out.byte(*tag)?;
                out.string(zone)?;
                out.long(*millis)?;
            }
            Self::BytesReference(bytes) => tagged_bytes(out, 14, bytes)?,
            Self::Text(bytes) => {
                out.byte(15)?;
                let len = i32::try_from(bytes.len())
                    .map_err(|_| Error::malformed("a text", "longer than an int"))?;
                out.int(len)?;
                out.bytes(bytes)?;
            }
            Self::Short(value) => {
                out.byte(16)?;
                out.bytes(&value.to_be_bytes())?;
            }
            Self::IntArray(values) => {
                out.byte(17)?;
                out.count(values.len())?;
                values.iter().try_for_each(|v| out.int(*v))?;
            }
            Self::LongArray(values) => {
                out.byte(18)?;
                out.count(values.len())?;
                values.iter().try_for_each(|v| out.long(*v))?;
            }
            Self::FloatArray(values) => {
                out.byte(19)?;
                out.count(values.len())?;
                values.iter().try_for_each(|v| write_float(out, *v))?;
            }
            Self::DoubleArray(values) => {
                out.byte(20)?;
                out.count(values.len())?;
                values.iter().try_for_each(|v| write_double(out, *v))?;
            }
            Self::BytesRef(bytes) => tagged_bytes(out, 21, bytes)?,
            Self::Set { ordered, items } => {
                tagged_values(out, if *ordered { 24 } else { 25 }, items)?
            }
            Self::BigInteger(digits) => {
                out.byte(26)?;
                out.string(digits)?;
            }
            Self::SemverRange(range) => {
                out.byte(27)?;
                out.string(range)?;
            }
            Self::GeoPoint { lat, lon } => {
                out.byte(22)?;
                write_double(out, *lat)?;
                write_double(out, *lon)?;
            }
            Self::ScriptedAvg { sum, count } => {
                out.byte(28)?;
                write_double(out, *sum)?;
                out.long(*count)?;
            }
        }
        Ok(())
    }
}

fn read_at(input: &mut Input<'_>, depth: usize) -> Result<GenericValue, Error> {
    if depth > MAX_DEPTH {
        return Err(Error::malformed("a generic value", "nested past 64"));
    }
    let what = "a generic value";
    let tag = input.byte(what)?;
    Ok(match tag {
        0xff => GenericValue::Null,
        0 => GenericValue::String(input.string(what)?),
        1 => GenericValue::Int(input.int(what)?),
        2 => GenericValue::Long(input.long(what)?),
        3 => GenericValue::Float(read_float(input)?),
        4 => GenericValue::Double(read_double(input)?),
        5 => GenericValue::Bool(input.bool(what)?),
        6 => GenericValue::ByteArray(input.bytes_reference(what)?.to_vec()),
        7 => GenericValue::List(read_values(input, depth)?),
        8 => GenericValue::Array(read_values(input, depth)?),
        9 | 10 => {
            // ALLOC: a key and a value take at least 2 bytes each; the count is checked against the bytes left.
            let count = input.count(2, what)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let key = input.string(what)?;
                entries.push((key, read_at(input, depth.saturating_add(1))?));
            }
            GenericValue::Map {
                ordered: tag == 9,
                entries,
            }
        }
        11 => GenericValue::Byte(i8::from_be_bytes([input.byte(what)?])),
        12 => GenericValue::Date(input.long(what)?),
        13 | 23 => GenericValue::ZonedDateTime {
            tag,
            zone: input.string(what)?,
            millis: input.long(what)?,
        },
        14 => GenericValue::BytesReference(input.bytes_reference(what)?.to_vec()),
        15 => {
            let len = usize::try_from(input.int(what)?)
                .map_err(|_| Error::malformed("a text", "a negative length"))?;
            GenericValue::Text(input.take(len, what)?.to_vec())
        }
        16 => {
            let bytes = input.take(2, what)?;
            GenericValue::Short(i16::from_be_bytes([bytes[0], bytes[1]]))
        }
        17 => GenericValue::IntArray(read_fixed(input, 4, |i| i.int(what).map_err(Error::from))?),
        18 => GenericValue::LongArray(read_fixed(input, 8, |i| i.long(what).map_err(Error::from))?),
        19 => GenericValue::FloatArray(read_fixed(input, 4, read_float)?),
        20 => GenericValue::DoubleArray(read_fixed(input, 8, read_double)?),
        21 => GenericValue::BytesRef(input.bytes_reference(what)?.to_vec()),
        24 | 25 => GenericValue::Set {
            ordered: tag == 24,
            items: read_values(input, depth)?,
        },
        22 => GenericValue::GeoPoint {
            lat: read_double(input)?,
            lon: read_double(input)?,
        },
        26 => GenericValue::BigInteger(input.string(what)?),
        27 => GenericValue::SemverRange(input.string(what)?),
        28 => GenericValue::ScriptedAvg {
            sum: read_double(input)?,
            count: input.long(what)?,
        },
        other => {
            return Err(Error::unsupported(
                "a generic value type",
                i8::from_be_bytes([other]).to_string(),
            ));
        }
    })
}

fn read_values(input: &mut Input<'_>, depth: usize) -> Result<Vec<GenericValue>, Error> {
    // ALLOC: each value takes at least 1 byte; the count is checked against the bytes left.
    let count = input.count(1, "a generic value list")?;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        items.push(read_at(input, depth.saturating_add(1))?);
    }
    Ok(items)
}

fn read_fixed<T>(
    input: &mut Input<'_>,
    width: usize,
    mut one: impl FnMut(&mut Input<'_>) -> Result<T, Error>,
) -> Result<Vec<T>, Error> {
    // ALLOC: each element takes `width` bytes; the count is checked against the bytes left.
    let count = input.count(width, "a generic value array")?;
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(one(input)?);
    }
    Ok(values)
}

/// `readFloat`: the IEEE bits as an int.
fn read_float(input: &mut Input<'_>) -> Result<f32, Error> {
    let bits = input.int("a float")?;
    Ok(f32::from_bits(u32::from_be_bytes(bits.to_be_bytes())))
}

/// `readDouble`: the IEEE bits as a long.
fn read_double(input: &mut Input<'_>) -> Result<f64, Error> {
    let bits = input.long("a double")?;
    Ok(f64::from_bits(u64::from_be_bytes(bits.to_be_bytes())))
}

/// `writeFloat`: `floatToIntBits`, which writes every NaN as `0x7fc00000`.
fn write_float(out: &mut Output<'_>, value: f32) -> Result<(), Error> {
    let value = if value.is_nan() { f32::NAN } else { value };
    out.int(i32::from_be_bytes(value.to_bits().to_be_bytes()))?;
    Ok(())
}

/// `writeDouble`: `doubleToLongBits`, which writes every NaN as
/// `0x7ff8000000000000`.
fn write_double(out: &mut Output<'_>, value: f64) -> Result<(), Error> {
    let value = if value.is_nan() { f64::NAN } else { value };
    out.long(i64::from_be_bytes(value.to_bits().to_be_bytes()))?;
    Ok(())
}

fn tagged_bytes(out: &mut Output<'_>, tag: u8, bytes: &[u8]) -> Result<(), Error> {
    out.byte(tag)?;
    out.bytes_reference(bytes)?;
    Ok(())
}

fn tagged_values(out: &mut Output<'_>, tag: u8, items: &[GenericValue]) -> Result<(), Error> {
    out.byte(tag)?;
    out.count(items.len())?;
    items.iter().try_for_each(|item| item.write(out))
}

#[cfg(test)]
#[path = "generic_tests.rs"]
mod tests;
