//! A range bound on a date field whose `format` is a pattern: read in the
//! field's formats, as `DateFieldType.rangeQuery` reads a bound the query
//! gave no `format` for, then handed on as an instant.
//!
//! A bound the first matching default or epoch format reads, a `now` bound
//! and a query that names its own `format` are left to the default reader.

use std::borrow::Cow;

use oss_doc::mapping::Format;

use crate::date::{DateFormat, DateSpec};
use crate::failure::Failure;
use crate::mapping_dates::DateFormats;

/// `text` and the spec to read it with: the field's pattern turned the anchor
/// into epoch milliseconds, and any date math after `||` is kept.
///
/// # Errors
///
/// `parse_exception` when no format of the field reads the anchor.
pub(crate) fn read<'v>(
    formats: Option<&DateFormats>,
    text: &'v str,
    round_up: bool,
    spec: DateSpec,
) -> Result<(Cow<'v, str>, DateSpec), Failure> {
    let Some(formats) = formats.filter(|_| spec.format == DateFormat::Default) else {
        return Ok((Cow::Borrowed(text), spec));
    };
    if text.starts_with("now") {
        return Ok((Cow::Borrowed(text), spec));
    }
    let math_at = text.find("||").unwrap_or(text.len());
    let (anchor, math) = text.split_at(math_at);
    for format in &formats.formats.0 {
        match format {
            Format::Pattern(p) => {
                if let Some(local) = p.parse_bound(anchor, round_up) {
                    let millis = if p.has_offset() {
                        local
                    } else {
                        spec.utc_of_local(local)
                    };
                    let spec = DateSpec {
                        format: DateFormat::Epoch,
                        ..spec
                    };
                    // ALLOC: one string a bound of a pattern date field.
                    return Ok((Cow::Owned(format!("{millis}{math}")), spec));
                }
            }
            other if other.parse_millis(anchor).is_some() => {
                return Ok((Cow::Borrowed(text), spec));
            }
            _ => {}
        }
    }
    // ALLOC: error path; one message.
    let inner = format!(
        "failed to parse date field [{anchor}] with format [{}]",
        formats.text
    );
    // ALLOC: error path; one message.
    Err(
        Failure::opensearch("parse_exception", format!("{inner}: [{inner}]")).caused_by(
            Failure::plain("illegal_argument_exception", inner).caused_by(Failure::plain(
                "date_time_parse_exception",
                "Failed to parse with all enclosed parsers",
            )),
        ),
    )
}
