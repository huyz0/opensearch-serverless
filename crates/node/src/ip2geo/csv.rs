//! A CSV reader that streams one record at a time: quoted fields, doubled
//! quotes and line breaks inside quotes, with a bound on one record's size.

use std::io::{self, BufRead, Read};

/// The most bytes one record may take, across its lines.
pub const MAX_RECORD_BYTES: usize = 64 * 1024;

/// Reads the next record of `input` into `fields`, replacing what they held;
/// false at the end of the input. A blank line is skipped.
///
/// # Errors
///
/// A read failure, a record over [`MAX_RECORD_BYTES`], bytes that are not
/// UTF-8, or a quote left open at the end of the input.
pub fn next_record<R: BufRead>(
    input: &mut R,
    fields: &mut Vec<String>,
    line: &mut String,
) -> io::Result<bool> {
    fields.clear();
    let mut record = 0usize;
    let mut open = false;
    let mut field = String::new();
    loop {
        line.clear();
        let room = u64::try_from(MAX_RECORD_BYTES.saturating_sub(record).saturating_add(1))
            .unwrap_or(u64::MAX);
        let read = input.by_ref().take(room).read_line(line)?;
        if read == 0 {
            if open {
                return Err(bad("a quoted field is not closed"));
            }
            return Ok(false);
        }
        record = record.saturating_add(read);
        if record > MAX_RECORD_BYTES {
            return Err(bad("a record is over 64 KiB"));
        }
        let text = line.trim_end_matches(['\n', '\r']);
        if !open && text.is_empty() && fields.is_empty() {
            record = 0;
            continue;
        }
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match (open, c) {
                (true, '"') if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                (true, '"') => open = false,
                (false, '"') if field.is_empty() => open = true,
                (false, ',') => {
                    // ALLOC: one field of a record, within the record bound.
                    fields.push(std::mem::take(&mut field));
                }
                _ => field.push(c),
            }
        }
        if open {
            field.push('\n');
            continue;
        }
        // ALLOC: the last field of a record, within the record bound.
        fields.push(field);
        return Ok(true);
    }
}

fn bad(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
