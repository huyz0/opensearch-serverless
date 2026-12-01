//! What a datasource's records hold: named text fields, each stored as a
//! length byte and its bytes, padded to the widest value the file has.

use super::TableError;

/// The most bytes of one value.
pub const MAX_VALUE_BYTES: usize = 255;
/// The most bytes of one record's payload.
pub const MAX_PAYLOAD_BYTES: usize = 4096;

/// The fields of a datasource, in file order, and the room each takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    columns: Vec<String>,
    widths: Vec<usize>,
}

impl Schema {
    /// A schema for `columns`, with no room for any value yet.
    pub fn new(columns: Vec<String>) -> Self {
        let widths = vec![0; columns.len()];
        Self { columns, widths }
    }

    /// The field names, in order.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The room each field has, in bytes.
    pub fn widths(&self) -> &[usize] {
        &self.widths
    }

    /// A schema with the room `widths` gives each of `columns`, as one that
    /// was stored.
    ///
    /// # Errors
    ///
    /// A different number of widths and columns, a width over 255 bytes or a
    /// payload over 4,096 bytes.
    pub fn from_parts(columns: Vec<String>, widths: Vec<usize>) -> Result<Self, TableError> {
        let schema = Self { columns, widths };
        if schema.columns.len() != schema.widths.len()
            || schema.widths.iter().any(|w| *w > MAX_VALUE_BYTES)
            || schema.payload_len() > MAX_PAYLOAD_BYTES
        {
            return Err(TableError::Corrupt("a stored schema is not valid".into()));
        }
        Ok(schema)
    }

    /// Makes room for `values`, one a column.
    ///
    /// # Errors
    ///
    /// A value over 255 bytes, or a payload over 4,096 bytes.
    pub fn widen(&mut self, values: &[String]) -> Result<(), TableError> {
        for (width, value) in self.widths.iter_mut().zip(values) {
            if value.len() > MAX_VALUE_BYTES {
                return Err(TableError::Range(format!(
                    "a value is {} bytes, over {MAX_VALUE_BYTES}",
                    value.len()
                )));
            }
            *width = (*width).max(value.len());
        }
        if self.payload_len() > MAX_PAYLOAD_BYTES {
            return Err(TableError::Range(format!(
                "a record's values take over {MAX_PAYLOAD_BYTES} bytes"
            )));
        }
        Ok(())
    }

    /// Bytes of one record's payload.
    pub fn payload_len(&self) -> usize {
        self.widths.iter().map(|w| w.saturating_add(1)).sum()
    }

    /// Appends `values` as a payload to `out`.
    ///
    /// # Errors
    ///
    /// A value wider than the room made for it.
    pub fn encode(&self, values: &[String], out: &mut Vec<u8>) -> Result<(), TableError> {
        for (width, value) in self.widths.iter().zip(values) {
            let bytes = value.as_bytes();
            let len = u8::try_from(bytes.len())
                .ok()
                .filter(|_| bytes.len() <= *width)
                .ok_or_else(|| TableError::Range("a value is wider than its room".into()))?;
            out.push(len);
            out.extend_from_slice(bytes);
            out.resize(
                out.len().saturating_add(width.saturating_sub(bytes.len())),
                0,
            );
        }
        Ok(())
    }

    /// The `(name, value)` pairs of a payload; an empty value is left out.
    ///
    /// # Errors
    ///
    /// A payload that is not [`Schema::payload_len`] bytes or holds bytes that
    /// are not UTF-8.
    pub fn decode<'a>(&'a self, payload: &'a [u8]) -> Result<Vec<(&'a str, &'a str)>, TableError> {
        let corrupt = |why: &str| TableError::Corrupt(why.to_owned());
        if payload.len() != self.payload_len() {
            return Err(corrupt("a payload is not the schema's width"));
        }
        // ALLOC: one pair a column, at most the payload bound.
        let mut out = Vec::new();
        let mut at = 0usize;
        for (name, width) in self.columns.iter().zip(&self.widths) {
            let len = usize::from(payload[at]);
            let start = at.saturating_add(1);
            let end = start.saturating_add(len);
            if len > *width {
                return Err(corrupt("a value is longer than its room"));
            }
            let text = std::str::from_utf8(&payload[start..end])
                .map_err(|_| corrupt("a value is not UTF-8"))?;
            if !text.is_empty() {
                out.push((name.as_str(), text));
            }
            at = start.saturating_add(*width);
        }
        Ok(out)
    }
}
