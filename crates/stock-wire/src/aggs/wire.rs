//! Stream helpers the aggregation results share: doubles, arrays of
//! doubles and ints, `InternalAggregation`'s size, and optional longs.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::search::wire::preallocated;

/// `readDouble`: the IEEE bits as a long.
pub(super) fn read_double(input: &mut Input<'_>, what: &'static str) -> Result<f64, Error> {
    let bits = input.long(what)?;
    Ok(f64::from_bits(u64::from_be_bytes(bits.to_be_bytes())))
}

/// `writeDouble`: `doubleToLongBits`, which writes every NaN as
/// `0x7ff8000000000000`.
pub(super) fn write_double(out: &mut Output<'_>, value: f64) -> Result<(), Error> {
    let value = if value.is_nan() { f64::NAN } else { value };
    out.long(i64::from_be_bytes(value.to_bits().to_be_bytes()))?;
    Ok(())
}

/// `readDoubleArray`: a count, then each double.
pub(super) fn read_doubles(input: &mut Input<'_>, what: &'static str) -> Result<Vec<f64>, Error> {
    // ALLOC: each double takes 8 bytes; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
    let count = input.count(8, what)?;
    let mut values = preallocated(count);
    for _ in 0..count {
        values.push(read_double(input, what)?);
    }
    Ok(values)
}

/// `writeDoubleArray`.
pub(super) fn write_doubles(out: &mut Output<'_>, values: &[f64]) -> Result<(), Error> {
    out.count(values.len())?;
    values.iter().try_for_each(|v| write_double(out, *v))
}

/// `readIntArray`: a count, then each int in four bytes.
pub(super) fn read_ints(input: &mut Input<'_>, what: &'static str) -> Result<Vec<i32>, Error> {
    // ALLOC: each int takes 4 bytes; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
    let count = input.count(4, what)?;
    let mut values = preallocated(count);
    for _ in 0..count {
        values.push(input.int(what)?);
    }
    Ok(values)
}

/// `writeIntArray`.
pub(super) fn write_ints(out: &mut Output<'_>, values: &[i32]) -> Result<(), Error> {
    out.count(values.len())?;
    values.iter().try_for_each(|v| Ok(out.int(*v)?))
}

/// `readOptionalLong`: a presence flag, then a fixed eight-byte long.
pub(super) fn read_optional_long(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<i64>, Error> {
    Ok(if input.bool(what)? {
        Some(input.long(what)?)
    } else {
        None
    })
}

/// `writeOptionalLong`.
pub(super) fn write_optional_long(out: &mut Output<'_>, value: Option<i64>) -> Result<(), Error> {
    out.bool(value.is_some())?;
    if let Some(v) = value {
        out.long(v)?;
    }
    Ok(())
}

/// A non-negative vlong, as Java's readers of counts take it.
pub(super) fn read_count(input: &mut Input<'_>, what: &'static str) -> Result<i64, Error> {
    let value = input.vlong(what)?;
    if value < 0 {
        return Err(Error::malformed(what, "a doc count is not negative"));
    }
    Ok(value)
}
