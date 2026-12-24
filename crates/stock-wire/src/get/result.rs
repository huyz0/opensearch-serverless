//! A document as a get returns it: `GetResult` and `GetResponse`.
//!
//! Ported from `server/src/main/java/org/opensearch/index/get/GetResult.java`
//! and `action/get/GetResponse.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::{DocumentField, Error};

/// `GetResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct GetResult {
    /// The index.
    pub index: String,
    /// The document id.
    pub id: String,
    /// Its sequence number, or -2 when not found.
    pub seq_no: i64,
    /// Its primary term, or 0.
    pub primary_term: i64,
    /// Its version, or -1.
    pub version: i64,
    /// The document, when it exists.
    pub found: Option<Found>,
}

/// What a found document carries.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The source bytes; empty when not fetched (Java reads an empty
    /// source as null and writes null as empty).
    pub source: Vec<u8>,
    /// The stored and docvalue fields asked for, in the order written.
    pub fields: Vec<DocumentField>,
    /// The metadata fields (`_routing`, `_ignored`), in the order written.
    pub meta_fields: Vec<DocumentField>,
}

fn read_fields(input: &mut Input<'_>) -> Result<Vec<DocumentField>, Error> {
    // ALLOC: a field takes at least 2 bytes; the count is checked against the bytes left.
    let count = input.count(2, "a get result's fields")?;
    let mut fields = Vec::with_capacity(count);
    for _ in 0..count {
        fields.push(DocumentField::read(input)?);
    }
    Ok(fields)
}

fn write_fields(out: &mut Output<'_>, fields: &[DocumentField]) -> Result<(), Error> {
    out.count(fields.len())?;
    fields.iter().try_for_each(|field| field.write(out))
}

impl GetResult {
    /// `GetResult(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads and [`DocumentField::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a get result";
        let index = input.string(what)?;
        let id = input.string(what)?;
        let seq_no = input.zlong(what)?;
        let primary_term = input.vlong(what)?;
        let version = input.long(what)?;
        let found = if input.bool(what)? {
            // ALLOC: the source, bounded by the frame it arrived in.
            let source = input.bytes_reference(what)?.to_vec();
            Some(Found {
                source,
                fields: read_fields(input)?,
                meta_fields: read_fields(input)?,
            })
        } else {
            None
        };
        Ok(Self {
            index,
            id,
            seq_no,
            primary_term,
            version,
            found,
        })
    }

    /// `GetResult.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.index)?;
        out.string(&self.id)?;
        out.zlong(self.seq_no)?;
        out.vlong(self.primary_term)?;
        out.long(self.version)?;
        out.bool(self.found.is_some())?;
        if let Some(found) = &self.found {
            out.bytes_reference(&found.source)?;
            write_fields(out, &found.fields)?;
            write_fields(out, &found.meta_fields)?;
        }
        Ok(())
    }
}
