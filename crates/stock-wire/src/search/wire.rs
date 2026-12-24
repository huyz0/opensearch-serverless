//! Stream primitives the search messages use and `oss_transport`'s stream
//! does not carry: floats, doubles, shorts, optional booleans, `Text`,
//! `BytesRef` and enum sets.
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/common/io/stream/StreamInput.java`
//! and `StreamOutput.java` at 3.10.0. Floats and doubles are kept as their
//! bits, so a `NaN` Java wrote comes back as the same bytes.

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

use crate::Error;

/// The most items a reader reserves before it has decoded any. A count is
/// checked against the bytes left, but nested readers each check against
/// nearly the same bytes, so reserving the whole count at every level of a
/// hit or an explanation would hold many times the message in memory at
/// once. Past this many, a vector grows only with the items decoded.
pub(crate) const PREALLOC: usize = 16;

/// A vector for `count` items, with at most [`PREALLOC`] reserved.
pub(crate) fn preallocated<T>(count: usize) -> Vec<T> {
    // ALLOC: at most PREALLOC items.
    Vec::with_capacity(count.min(PREALLOC))
}

/// `readFloat`: four big-endian bytes.
pub(crate) fn read_float(input: &mut Input<'_>, what: &'static str) -> Result<f32, Error> {
    let bits = input.int(what)?;
    Ok(f32::from_bits(u32::from_ne_bytes(bits.to_ne_bytes())))
}

/// `writeFloat`.
pub(crate) fn write_float(out: &mut Output<'_>, value: f32) -> Result<(), Error> {
    out.bytes(&value.to_bits().to_be_bytes())?;
    Ok(())
}

/// `readDouble`: eight big-endian bytes.
pub(crate) fn read_double(input: &mut Input<'_>, what: &'static str) -> Result<f64, Error> {
    let bits = input.long(what)?;
    Ok(f64::from_bits(u64::from_ne_bytes(bits.to_ne_bytes())))
}

/// `writeDouble`.
pub(crate) fn write_double(out: &mut Output<'_>, value: f64) -> Result<(), Error> {
    out.bytes(&value.to_bits().to_be_bytes())?;
    Ok(())
}

/// `readShort`: two big-endian bytes.
pub(crate) fn read_short(input: &mut Input<'_>, what: &'static str) -> Result<i16, Error> {
    let bytes = input.take(2, what)?;
    Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
}

/// `writeShort`.
pub(crate) fn write_short(out: &mut Output<'_>, value: i16) -> Result<(), Error> {
    out.bytes(&value.to_be_bytes())?;
    Ok(())
}

/// `readOptionalBoolean`: 0, 1, or 2 for none.
pub(crate) fn read_optional_bool(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<bool>, Error> {
    match input.byte(what)? {
        0 => Ok(Some(false)),
        1 => Ok(Some(true)),
        2 => Ok(None),
        _ => Err(Error::malformed(what, "an optional boolean is 0, 1 or 2")),
    }
}

/// `writeOptionalBoolean`.
pub(crate) fn write_optional_bool(out: &mut Output<'_>, value: Option<bool>) -> Result<(), Error> {
    out.byte(match value {
        Some(false) => 0,
        Some(true) => 1,
        None => 2,
    })?;
    Ok(())
}

/// Bytes of a `Text`: an int length, then UTF-8.
fn text_bytes(input: &mut Input<'_>, length: i32, what: &'static str) -> Result<String, Error> {
    let length =
        usize::try_from(length).map_err(|_| Error::malformed(what, "a text length is negative"))?;
    let bytes = input.take(length, what)?;
    // ALLOC: `length` bytes, already present in the input.
    String::from_utf8(bytes.to_vec()).map_err(|_| Error::malformed(what, "text is not UTF-8"))
}

/// `readText`.
pub(crate) fn read_text(input: &mut Input<'_>, what: &'static str) -> Result<String, Error> {
    let length = input.int(what)?;
    text_bytes(input, length, what)
}

/// `readOptionalText`: a length of -1 is none.
pub(crate) fn read_optional_text(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<String>, Error> {
    let length = input.int(what)?;
    if length == -1 {
        return Ok(None);
    }
    text_bytes(input, length, what).map(Some)
}

fn length(len: usize, what: &'static str) -> Result<i32, Error> {
    i32::try_from(len).map_err(|_| {
        Error::Wire(WireError::TooLarge {
            what,
            limit: u64::from(i32::MAX.unsigned_abs()),
            actual: len as u64,
        })
    })
}

/// `writeText`.
pub(crate) fn write_text(out: &mut Output<'_>, value: &str) -> Result<(), Error> {
    out.int(length(value.len(), "a text")?)?;
    out.bytes(value.as_bytes())?;
    Ok(())
}

/// `writeOptionalText`.
pub(crate) fn write_optional_text(out: &mut Output<'_>, value: Option<&str>) -> Result<(), Error> {
    match value {
        Some(text) => write_text(out, text),
        None => {
            out.int(-1)?;
            Ok(())
        }
    }
}

/// `readBytesRef`: a vint length, then the bytes.
pub(crate) fn read_bytes_ref(input: &mut Input<'_>, what: &'static str) -> Result<Vec<u8>, Error> {
    let length = input.count(1, what)?;
    // ALLOC: `length` bytes, already present in the input.
    Ok(input.take(length, what)?.to_vec())
}

/// `writeBytesRef`.
pub(crate) fn write_bytes_ref(out: &mut Output<'_>, value: &[u8]) -> Result<(), Error> {
    out.count(value.len())?;
    out.bytes(value)?;
    Ok(())
}

/// `readEnum`: a vint ordinal below `values`.
pub(crate) fn read_enum(
    input: &mut Input<'_>,
    values: u8,
    what: &'static str,
) -> Result<u8, Error> {
    let ordinal = input.vint(what)?;
    u8::try_from(ordinal)
        .ok()
        .filter(|o| *o < values)
        .ok_or_else(|| Error::unsupported(what, ordinal.to_string()))
}

/// `readEnumSet`: a count, then each ordinal; kept as a bit a constant.
/// Java writes the set in ordinal order, which [`write_enum_set`] repeats.
pub(crate) fn read_enum_set(
    input: &mut Input<'_>,
    values: u8,
    what: &'static str,
) -> Result<u8, Error> {
    let count = input.count(1, what)?;
    let mut set = 0_u8;
    for _ in 0..count {
        set |= 1 << read_enum(input, values, what)?;
    }
    Ok(set)
}

/// `writeEnumSet`, in ordinal order.
pub(crate) fn write_enum_set(out: &mut Output<'_>, set: u8) -> Result<(), Error> {
    out.vint(i32::try_from(set.count_ones()).unwrap_or(0))?;
    for ordinal in 0..8_u8 {
        if set & (1 << ordinal) != 0 {
            out.vint(i32::from(ordinal))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(f: impl FnOnce(&mut Output<'_>) -> Result<(), Error>) -> Vec<u8> {
        let mut buf = Vec::new();
        f(&mut Output::new(&mut buf, 1 << 16)).unwrap();
        buf
    }

    #[test]
    fn a_reservation_covers_a_small_count_and_stops_at_the_cap() {
        assert!(preallocated::<u64>(3).capacity() >= 3);
        assert!(preallocated::<u64>(PREALLOC).capacity() >= PREALLOC);
        // The allocator may round up, but not to a declared count of a million.
        assert!(preallocated::<u64>(1 << 20).capacity() < 1 << 10);
    }

    #[test]
    fn numbers_keep_their_bits() {
        let nan = f32::from_bits(0x7fc0_0001);
        let bytes = written(|o| write_float(o, nan));
        assert_eq!(bytes, [0x7f, 0xc0, 0, 1]);
        assert_eq!(
            read_float(&mut Input::new(&bytes), "f").unwrap().to_bits(),
            0x7fc0_0001
        );
        let bytes = written(|o| write_double(o, -1.5));
        assert_eq!(read_double(&mut Input::new(&bytes), "d").unwrap(), -1.5);
        let bytes = written(|o| write_short(o, -2));
        assert_eq!(bytes, [0xff, 0xfe]);
        assert_eq!(read_short(&mut Input::new(&bytes), "s").unwrap(), -2);
    }

    #[test]
    fn optional_booleans_and_texts() {
        for value in [Some(false), Some(true), None] {
            let bytes = written(|o| write_optional_bool(o, value));
            assert_eq!(
                read_optional_bool(&mut Input::new(&bytes), "b").unwrap(),
                value
            );
        }
        assert!(read_optional_bool(&mut Input::new(&[3]), "b").is_err());
        let bytes = written(|o| write_optional_text(o, None));
        assert_eq!(bytes, [0xff; 4]);
        assert_eq!(
            read_optional_text(&mut Input::new(&bytes), "t").unwrap(),
            None
        );
        let bytes = written(|o| write_optional_text(o, Some("é")));
        assert_eq!(bytes, [0, 0, 0, 2, 0xc3, 0xa9]);
        assert_eq!(
            read_optional_text(&mut Input::new(&bytes), "t")
                .unwrap()
                .as_deref(),
            Some("é")
        );
        assert!(read_text(&mut Input::new(&[0xff, 0xff, 0xff, 0xfe]), "t").is_err());
        assert!(read_text(&mut Input::new(&[0, 0, 0, 1, 0xff]), "t").is_err());
        assert!(read_text(&mut Input::new(&[0, 0, 0, 9, b'a']), "t").is_err());
    }

    #[test]
    fn enums_out_of_range_are_refused_by_ordinal() {
        assert_eq!(
            read_enum(&mut Input::new(&[3]), 3, "a relation").unwrap_err(),
            Error::unsupported("a relation", "3")
        );
        let bytes = written(|o| write_enum_set(o, 0b101));
        assert_eq!(bytes, [2, 0, 2]);
        assert_eq!(
            read_enum_set(&mut Input::new(&bytes), 3, "s").unwrap(),
            0b101
        );
        let bytes = written(|o| write_bytes_ref(o, b"ab"));
        assert_eq!(read_bytes_ref(&mut Input::new(&bytes), "r").unwrap(), b"ab");
    }
}
