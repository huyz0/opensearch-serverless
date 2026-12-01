//! Turns a datasource's CSV into range tables, in two streaming passes: the
//! first sizes the fields, the second writes the records.

use std::io::BufRead;

use super::cidr;
use super::csv::next_record;
use super::schema::Schema;
use super::{Family, Layout, TableBuilder};

/// A failure to load a CSV, with the record it happened at; the header is 1.
#[derive(Debug, PartialEq, Eq)]
pub struct LoadError {
    /// The record's position, counting the header as the first.
    pub row: u64,
    /// What is wrong with it.
    pub reason: String,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "row {}: {}", self.row, self.reason)
    }
}

impl std::error::Error for LoadError {}

/// What a build leaves: the index of each family's table and the counts.
#[derive(Debug)]
pub struct Loaded {
    /// The IPv4 table's index bytes.
    pub v4: Vec<u8>,
    /// The IPv6 table's index bytes.
    pub v6: Vec<u8>,
    /// IPv4 ranges written.
    pub v4_ranges: u64,
    /// IPv6 ranges written.
    pub v6_ranges: u64,
}

fn at(row: u64, reason: impl Into<String>) -> LoadError {
    LoadError {
        row,
        reason: reason.into(),
    }
}

/// Reads the header: `cidr` or `network`, then the fields.
fn header<R: BufRead>(
    input: &mut R,
    fields: &mut Vec<String>,
    line: &mut String,
) -> Result<Schema, LoadError> {
    if !next_record(input, fields, line).map_err(|e| at(1, e.to_string()))? {
        return Err(at(1, "the file is empty"));
    }
    let first = fields.first().map(|f| f.trim_start_matches('\u{feff}'));
    if !matches!(first, Some("cidr" | "network")) {
        return Err(at(1, "the first column must be [cidr] or [network]"));
    }
    if fields.len() < 2 {
        return Err(at(1, "the file names no field after the cidr"));
    }
    // ALLOC: one name a column, within the record bound.
    Ok(Schema::new(fields[1..].to_vec()))
}

/// Sizes the fields of the CSV in `input`.
///
/// # Errors
///
/// A header that is not a cidr column and fields, a row with another number
/// of columns, a value over 255 bytes, or a record that does not read.
pub fn scan<R: BufRead>(mut input: R) -> Result<Schema, LoadError> {
    let (mut fields, mut line) = (Vec::new(), String::new());
    let mut schema = header(&mut input, &mut fields, &mut line)?;
    let width = schema.columns().len().saturating_add(1);
    let mut row = 1u64;
    loop {
        row = row.saturating_add(1);
        if !next_record(&mut input, &mut fields, &mut line).map_err(|e| at(row, e.to_string()))? {
            return Ok(schema);
        }
        if fields.len() != width {
            return Err(at(
                row,
                format!("{} columns, the header has {width}", fields.len()),
            ));
        }
        schema
            .widen(&fields[1..])
            .map_err(|e| at(row, e.to_string()))?;
    }
}

/// Writes the records of the CSV in `input` as two tables, handing each
/// family's records to its sink; the CSV must be in address order within a
/// family, and `schema` is what [`scan`] made of the same file.
///
/// # Errors
///
/// A row that is out of order, overlaps, has no address block or holds a
/// value `schema` has no room for.
pub fn build<R: BufRead>(
    mut input: R,
    schema: &Schema,
    v4: &mut dyn FnMut(&[u8]),
    v6: &mut dyn FnMut(&[u8]),
) -> Result<Loaded, LoadError> {
    let (mut fields, mut line) = (Vec::new(), String::new());
    let read = header(&mut input, &mut fields, &mut line)?;
    if read.columns() != schema.columns() {
        return Err(at(1, "the header is not the one that was scanned"));
    }
    let layout = |family| Layout {
        family,
        payload: schema.payload_len(),
    };
    let mut tables = [
        TableBuilder::new(layout(Family::V4)),
        TableBuilder::new(layout(Family::V6)),
    ];
    let mut ranges = [0u64; 2];
    // ALLOC: one payload, at most 4 KiB.
    let mut payload = Vec::new();
    let width = schema.columns().len().saturating_add(1);
    let mut row = 1u64;
    loop {
        row = row.saturating_add(1);
        if !next_record(&mut input, &mut fields, &mut line).map_err(|e| at(row, e.to_string()))? {
            break;
        }
        if fields.len() != width {
            return Err(at(
                row,
                format!("{} columns, the header has {width}", fields.len()),
            ));
        }
        let (family, start, end) = cidr::parse(&fields[0]).map_err(|e| at(row, e))?;
        payload.clear();
        schema
            .encode(&fields[1..], &mut payload)
            .map_err(|e| at(row, e.to_string()))?;
        let slot = usize::from(family == Family::V6);
        let pushed = if slot == 0 {
            tables[0].push(start, end, &payload, v4)
        } else {
            tables[1].push(start, end, &payload, v6)
        };
        pushed.map_err(|e| at(row, e.to_string()))?;
        ranges[slot] = ranges[slot].saturating_add(1);
    }
    let [t4, t6] = tables;
    Ok(Loaded {
        v4: t4.finish(v4),
        v6: t6.finish(v6),
        v4_ranges: ranges[0],
        v6_ranges: ranges[1],
    })
}
