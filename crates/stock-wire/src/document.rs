//! `DocumentField`: a named field and its values, as a get result and a
//! search hit carry them.
//!
//! Ported from `server/src/main/java/org/opensearch/common/document/DocumentField.java`
//! at 3.10.0: the stream constructor and `writeTo`.

use oss_transport::stream::{Input, Output};

use crate::common::preallocated;
use crate::{Error, GenericValue};

/// A field and its values.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentField {
    /// The field name.
    pub name: String,
    /// The values, each a generic value.
    pub values: Vec<GenericValue>,
}

impl DocumentField {
    /// `DocumentField(StreamInput)`: the name, then a list of generic
    /// values.
    ///
    /// # Errors
    ///
    /// As [`GenericValue::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let name = input.string("a document field")?;
        let count = input.count(1, "a document field's values")?;
        // ALLOC: up to `PREALLOC` values up front, then only as values decode.
        let mut values = preallocated(count);
        for _ in 0..count {
            values.push(GenericValue::read(input)?);
        }
        Ok(Self { name, values })
    }

    /// `DocumentField.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.name)?;
        out.count(self.values.len())?;
        self.values.iter().try_for_each(|value| value.write(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_is_its_name_then_its_values() {
        let field = DocumentField {
            name: "tags".to_owned(),
            values: vec![GenericValue::String("a".to_owned()), GenericValue::Long(1)],
        };
        let mut buf = Vec::new();
        field.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
        assert_eq!(&buf[..6], b"\x04tags\x02");
        let mut input = Input::new(&buf);
        assert_eq!(DocumentField::read(&mut input).unwrap(), field);
        assert_eq!(input.remaining(), 0);
        assert!(DocumentField::read(&mut Input::new(b"\x01x\x05\x00")).is_err());
    }
}
