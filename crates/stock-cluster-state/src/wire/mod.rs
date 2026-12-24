//! Stream encodings the cluster state uses beyond those `oss-transport`
//! has: fixed-width numbers, optional values, byte arrays, and the generic
//! values and settings in [`generic`] and [`settings`].
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/common/io/stream/StreamInput.java`
//! and `StreamOutput.java` at 3.10.0.

pub mod generic;
pub mod settings;

use oss_transport::stream::{Input, Output};

use crate::error::StateError;

/// The most items a reader reserves room for before it has read them. A
/// count is checked against the remaining input, but nested values each
/// check against the same bytes, so reserving the whole count at every
/// level could allocate far more than the input; past this cap a vector
/// grows as its items arrive.
pub const PREALLOC_CAP: usize = 1024;

/// A vector with room for `count` items, at most [`PREALLOC_CAP`].
pub fn vec_for<T>(count: usize) -> Vec<T> {
    // ALLOC: at most `PREALLOC_CAP` items up front; the rest as they are read.
    Vec::with_capacity(count.min(PREALLOC_CAP))
}

/// `readShort`: two bytes, big-endian.
pub fn read_short(input: &mut Input<'_>, what: &'static str) -> Result<i16, StateError> {
    let bytes = input.take(2, what)?;
    Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
}

/// `writeShort`.
pub fn write_short(out: &mut Output<'_>, value: i16) -> Result<(), StateError> {
    Ok(out.bytes(&value.to_be_bytes())?)
}

/// `readFloat`: an int's bits. Kept as bits so a value writes back exactly.
pub fn read_float_bits(input: &mut Input<'_>, what: &'static str) -> Result<u32, StateError> {
    Ok(u32::from_ne_bytes(input.int(what)?.to_ne_bytes()))
}

/// `writeFloat`, from bits.
pub fn write_float_bits(out: &mut Output<'_>, bits: u32) -> Result<(), StateError> {
    Ok(out.int(i32::from_ne_bytes(bits.to_ne_bytes()))?)
}

/// `readDouble`: a long's bits, kept as bits.
pub fn read_double_bits(input: &mut Input<'_>, what: &'static str) -> Result<u64, StateError> {
    Ok(u64::from_ne_bytes(input.long(what)?.to_ne_bytes()))
}

/// `writeDouble`, from bits.
pub fn write_double_bits(out: &mut Output<'_>, bits: u64) -> Result<(), StateError> {
    Ok(out.long(i64::from_ne_bytes(bits.to_ne_bytes()))?)
}

/// `readOptionalBoolean`: 0, 1, or 2 for none.
pub fn read_optional_bool(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<bool>, StateError> {
    match input.byte(what)? {
        0 => Ok(Some(false)),
        1 => Ok(Some(true)),
        2 => Ok(None),
        _ => Err(StateError::malformed(
            what,
            "an optional boolean is 0, 1 or 2",
        )),
    }
}

/// `writeOptionalBoolean`.
pub fn write_optional_bool(out: &mut Output<'_>, value: Option<bool>) -> Result<(), StateError> {
    Ok(out.byte(match value {
        Some(false) => 0,
        Some(true) => 1,
        None => 2,
    })?)
}

/// `readOptionalVInt`.
pub fn read_optional_vint(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<i32>, StateError> {
    if input.bool(what)? {
        Ok(Some(input.vint(what)?))
    } else {
        Ok(None)
    }
}

/// `writeOptionalVInt`.
pub fn write_optional_vint(out: &mut Output<'_>, value: Option<i32>) -> Result<(), StateError> {
    match value {
        None => Ok(out.bool(false)?),
        Some(v) => {
            out.bool(true)?;
            Ok(out.vint(v)?)
        }
    }
}

/// `readByteArray`: a length, then the bytes.
pub fn read_byte_array(input: &mut Input<'_>, what: &'static str) -> Result<Vec<u8>, StateError> {
    // ALLOC: at most the remaining input (checked by `count`).
    Ok(input.bytes_reference(what)?.to_vec())
}

/// `writeByteArray`.
pub fn write_byte_array(out: &mut Output<'_>, bytes: &[u8]) -> Result<(), StateError> {
    Ok(out.bytes_reference(bytes)?)
}

/// `readOptionalStringList`.
pub fn read_optional_string_list(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<Vec<String>>, StateError> {
    if input.bool(what)? {
        Ok(Some(input.string_array(what)?))
    } else {
        Ok(None)
    }
}

/// `writeOptionalStringCollection`.
pub fn write_optional_string_list(
    out: &mut Output<'_>,
    values: Option<&[String]>,
) -> Result<(), StateError> {
    match values {
        None => Ok(out.bool(false)?),
        Some(values) => {
            out.bool(true)?;
            write_strings(out, values)
        }
    }
}

/// `writeStringCollection` / `writeStringArray`.
pub fn write_strings(out: &mut Output<'_>, values: &[String]) -> Result<(), StateError> {
    out.count(values.len())?;
    for value in values {
        out.string(value)?;
    }
    Ok(())
}

/// Reads `count` items, each at least `min_each` bytes, with `read`.
pub fn read_list<'a, T>(
    input: &mut Input<'a>,
    min_each: usize,
    what: &'static str,
    mut read: impl FnMut(&mut Input<'a>) -> Result<T, StateError>,
) -> Result<Vec<T>, StateError> {
    let count = input.count(min_each, what)?;
    let mut items = vec_for(count);
    for _ in 0..count {
        items.push(read(input)?);
    }
    Ok(items)
}

/// Writes a count, then each item with `write`.
pub fn write_list<T>(
    out: &mut Output<'_>,
    items: &[T],
    mut write: impl FnMut(&mut Output<'_>, &T) -> Result<(), StateError>,
) -> Result<(), StateError> {
    out.count(items.len())?;
    for item in items {
        write(out, item)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(f: impl FnOnce(&mut Output<'_>) -> Result<(), StateError>) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 20);
        f(&mut out).expect("write");
        buf
    }

    #[test]
    fn fixed_and_optional_values_round_trip() {
        let bytes = written(|o| {
            write_short(o, -2)?;
            write_float_bits(o, 1.5f32.to_bits())?;
            write_double_bits(o, (-0.25f64).to_bits())?;
            write_optional_bool(o, Some(true))?;
            write_optional_bool(o, Some(false))?;
            write_optional_bool(o, None)?;
            write_optional_vint(o, Some(7))?;
            write_optional_vint(o, None)?;
            write_byte_array(o, b"ab")?;
            write_optional_string_list(o, Some(&["x".into()]))?;
            write_optional_string_list(o, None)
        });
        let mut input = Input::new(&bytes);
        let w = "t";
        assert_eq!(read_short(&mut input, w).unwrap(), -2);
        assert_eq!(f32::from_bits(read_float_bits(&mut input, w).unwrap()), 1.5);
        assert_eq!(
            f64::from_bits(read_double_bits(&mut input, w).unwrap()),
            -0.25
        );
        assert_eq!(read_optional_bool(&mut input, w).unwrap(), Some(true));
        assert_eq!(read_optional_bool(&mut input, w).unwrap(), Some(false));
        assert_eq!(read_optional_bool(&mut input, w).unwrap(), None);
        assert_eq!(read_optional_vint(&mut input, w).unwrap(), Some(7));
        assert_eq!(read_optional_vint(&mut input, w).unwrap(), None);
        assert_eq!(read_byte_array(&mut input, w).unwrap(), b"ab");
        assert_eq!(
            read_optional_string_list(&mut input, w).unwrap(),
            Some(vec!["x".to_owned()])
        );
        assert_eq!(read_optional_string_list(&mut input, w).unwrap(), None);
        assert_eq!(input.remaining(), 0);
    }

    #[test]
    fn room_reserved_up_front_is_capped() {
        assert!(vec_for::<u64>(1 << 30).capacity() <= PREALLOC_CAP);
        assert!(vec_for::<u64>(3).capacity() >= 3);
    }

    #[test]
    fn a_bad_optional_boolean_is_refused() {
        let mut input = Input::new(&[3]);
        assert!(read_optional_bool(&mut input, "t").is_err());
        let mut short = Input::new(&[1]);
        assert!(read_short(&mut short, "t").is_err());
    }

    #[test]
    fn lists_round_trip_and_refuse_a_count_past_the_input() {
        let bytes = written(|o| write_list(o, &[1i32, 2, 3], |o, v| Ok(o.vint(*v)?)));
        let mut input = Input::new(&bytes);
        let back = read_list(&mut input, 1, "t", |i| Ok(i.vint("t")?)).unwrap();
        assert_eq!(back, [1, 2, 3]);
        let mut huge = Input::new(&[0xff, 0xff, 0xff, 0x07]);
        assert!(read_list(&mut huge, 1, "t", |i| Ok(i.vint("t")?)).is_err());
    }
}
