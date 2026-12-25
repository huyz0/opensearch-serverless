//! Sort values and sort fields as stock's `Lucene` helper writes them.
//!
//! Ported from `server/src/main/java/org/opensearch/common/lucene/Lucene.java`
//! at 3.10.0: `readSortValue`/`writeSortValue` (the typed value of a sort
//! key) and `readSortField`/`writeSortField`. The aggregation codecs import
//! them from here.

use oss_transport::stream::{Input, Output};

use super::wire::{
    preallocated, read_bytes_ref, read_double, read_enum, read_float, read_short, write_bytes_ref,
    write_double, write_float, write_short,
};
use crate::{Error, GenericValue};

/// A sort value: one key of a sorted hit, the bound of a `MinAndMax`, or a
/// collapse key. Stock writes a type byte, then the value.
#[derive(Debug, Clone, PartialEq)]
pub enum SortValue {
    /// Type 0.
    Null,
    /// Type 1.
    String(String),
    /// Type 2.
    Int(i32),
    /// Type 3.
    Long(i64),
    /// Type 4.
    Float(f32),
    /// Type 5.
    Double(f64),
    /// Type 6.
    Byte(i8),
    /// Type 7.
    Short(i16),
    /// Type 8.
    Bool(bool),
    /// Type 9: a `BytesRef`, the key of a keyword sort.
    Bytes(Vec<u8>),
    /// Type 10: a `BigInteger` as its decimal string (an unsigned long).
    BigInteger(String),
}

impl SortValue {
    /// `Lucene.readSortValue`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a type byte stock does not write.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(match input.byte("a sort value type")? {
            0 => Self::Null,
            1 => Self::String(input.string("a sort value")?),
            2 => Self::Int(input.int("a sort value")?),
            3 => Self::Long(input.long("a sort value")?),
            4 => Self::Float(read_float(input, "a sort value")?),
            5 => Self::Double(read_double(input, "a sort value")?),
            6 => Self::Byte(i8::from_ne_bytes([input.byte("a sort value")?])),
            7 => Self::Short(read_short(input, "a sort value")?),
            8 => Self::Bool(input.bool("a sort value")?),
            9 => Self::Bytes(read_bytes_ref(input, "a sort value")?),
            10 => Self::BigInteger(input.string("a sort value")?),
            other => return Err(Error::unsupported("a sort value type", other.to_string())),
        })
    }

    /// `Lucene.writeSortValue`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::Null => out.byte(0)?,
            Self::String(value) => {
                out.byte(1)?;
                out.string(value)?;
            }
            Self::Int(value) => {
                out.byte(2)?;
                out.int(*value)?;
            }
            Self::Long(value) => {
                out.byte(3)?;
                out.long(*value)?;
            }
            Self::Float(value) => {
                out.byte(4)?;
                write_float(out, *value)?;
            }
            Self::Double(value) => {
                out.byte(5)?;
                write_double(out, *value)?;
            }
            Self::Byte(value) => {
                out.byte(6)?;
                out.byte(value.to_ne_bytes()[0])?;
            }
            Self::Short(value) => {
                out.byte(7)?;
                write_short(out, *value)?;
            }
            Self::Bool(value) => {
                out.byte(8)?;
                out.bool(*value)?;
            }
            Self::Bytes(value) => {
                out.byte(9)?;
                write_bytes_ref(out, value)?;
            }
            Self::BigInteger(value) => {
                out.byte(10)?;
                out.string(value)?;
            }
        }
        Ok(())
    }
}

/// `readArray(Lucene::readSortValue)`: a count, then each value.
pub(crate) fn read_sort_values(input: &mut Input<'_>) -> Result<Vec<SortValue>, Error> {
    let count = input.count(1, "sort values")?;
    // ALLOC: up to `PREALLOC` items up front, then only as items decode.
    let mut values = preallocated(count);
    for _ in 0..count {
        values.push(SortValue::read(input)?);
    }
    Ok(values)
}

/// `writeArray(Lucene::writeSortValue)`.
pub(crate) fn write_sort_values(out: &mut Output<'_>, values: &[SortValue]) -> Result<(), Error> {
    out.count(values.len())?;
    for value in values {
        value.write(out)?;
    }
    Ok(())
}

/// A sort field's missing value as `writeMissingValue` writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum MissingValue {
    /// Id 0: a generic value, null when the field sets none.
    Value(GenericValue),
    /// Id 1: `SortField.STRING_FIRST`.
    StringFirst,
    /// Id 2: `SortField.STRING_LAST`.
    StringLast,
}

/// A Lucene `SortField` as stock sends it for merging top docs: the field,
/// the type, the missing value and the order.
#[derive(Debug, Clone, PartialEq)]
pub struct SortField {
    /// The field, none for a score or doc sort.
    pub field: Option<String>,
    /// `SortField.Type`'s ordinal: 0 score, 1 doc, 2 string, 3 int,
    /// 4 float, 5 long, 6 double, 7 custom, 8 string value, 9 rewriteable.
    pub sort_type: u8,
    /// The missing value.
    pub missing: MissingValue,
    /// Whether the order is reversed.
    pub reverse: bool,
}

impl SortField {
    /// How many `SortField.Type` values Lucene 10 has.
    const TYPES: u8 = 10;

    /// `Lucene.readSortField`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a type ordinal or missing value id
    /// stock does not write.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let field = if input.bool("a sort field name")? {
            Some(input.string("a sort field name")?)
        } else {
            None
        };
        let sort_type = read_enum(input, Self::TYPES, "a sort field type")?;
        let missing = match input.byte("a missing value id")? {
            0 => MissingValue::Value(GenericValue::read(input)?),
            1 => MissingValue::StringFirst,
            2 => MissingValue::StringLast,
            other => return Err(Error::unsupported("a missing value id", other.to_string())),
        };
        let reverse = input.bool("a sort order")?;
        Ok(Self {
            field,
            sort_type,
            missing,
            reverse,
        })
    }

    /// `Lucene.writeSortField`, for a field already reduced to a plain
    /// `SortField` as stock reduces one before writing it.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match &self.field {
            Some(field) => {
                out.bool(true)?;
                out.string(field)?;
            }
            None => out.bool(false)?,
        }
        out.vint(i32::from(self.sort_type))?;
        match &self.missing {
            MissingValue::Value(value) => {
                out.byte(0)?;
                value.write(out)?;
            }
            MissingValue::StringFirst => out.byte(1)?,
            MissingValue::StringLast => out.byte(2)?,
        }
        out.bool(self.reverse)?;
        Ok(())
    }
}

/// `readArray(Lucene::readSortField)`.
pub(crate) fn read_sort_fields(input: &mut Input<'_>) -> Result<Vec<SortField>, Error> {
    // A field is at least its flag, type, missing id, a value and its order.
    let count = input.count(4, "sort fields")?;
    // ALLOC: up to `PREALLOC` items up front, then only as items decode.
    let mut fields = preallocated(count);
    for _ in 0..count {
        fields.push(SortField::read(input)?);
    }
    Ok(fields)
}

/// `writeArray(Lucene::writeSortField)`.
pub(crate) fn write_sort_fields(out: &mut Output<'_>, fields: &[SortField]) -> Result<(), Error> {
    out.count(fields.len())?;
    for field in fields {
        field.write(out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::top_docs::{TopDocs, TotalHits};
    use super::*;

    fn round_trip(value: &SortValue) {
        let mut buf = Vec::new();
        value.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(&SortValue::read(&mut input).unwrap(), value);
        input.finish("a sort value").unwrap();
    }

    #[test]
    fn every_sort_value_kind_round_trips() {
        for value in [
            SortValue::Null,
            SortValue::String("é".into()),
            SortValue::Int(-3),
            SortValue::Long(i64::MIN),
            SortValue::Float(1.5),
            SortValue::Double(-0.25),
            SortValue::Byte(-1),
            SortValue::Short(300),
            SortValue::Bool(true),
            SortValue::Bytes(b"abc".to_vec()),
            SortValue::BigInteger("18446744073709551615".into()),
        ] {
            round_trip(&value);
        }
    }

    #[test]
    fn unknown_kinds_are_refused_by_number() {
        assert_eq!(
            SortValue::read(&mut Input::new(&[11])).unwrap_err(),
            Error::unsupported("a sort value type", "11")
        );
        assert_eq!(
            TopDocs::read(&mut Input::new(&[3])).unwrap_err(),
            Error::unsupported("a top docs kind", "3")
        );
        // No name, type 10 (past REWRITEABLE).
        assert_eq!(
            SortField::read(&mut Input::new(&[0, 10])).unwrap_err(),
            Error::unsupported("a sort field type", "10")
        );
        // No name, type 5, missing id 3.
        assert_eq!(
            SortField::read(&mut Input::new(&[0, 5, 3])).unwrap_err(),
            Error::unsupported("a missing value id", "3")
        );
        // Total 1, relation 2.
        assert_eq!(
            TotalHits::read(&mut Input::new(&[1, 2])).unwrap_err(),
            Error::unsupported("a total hits relation", "2")
        );
    }
}
