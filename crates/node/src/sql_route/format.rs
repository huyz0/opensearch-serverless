//! The output format a SQL or PPL request asks for.

use oss_query::Format;
use oss_rest::Request;

/// The format a request asks for (any case), or the name the plugin has no executor for.
pub(super) fn format_of(req: &Request<'_>, ppl: bool) -> Result<Format, String> {
    let Some(name) = req.param("format") else {
        return Ok(Format::Jdbc);
    };
    match name.to_ascii_lowercase().as_str() {
        "jdbc" => Ok(Format::Jdbc),
        "csv" => {
            // Only the word `true` keeps the quote that defuses a formula-like cell.
            let keep = req
                .param("sanitize")
                .is_none_or(|v| v.eq_ignore_ascii_case("true"));
            Ok(if keep {
                Format::Csv
            } else {
                Format::CsvUnsanitized
            })
        }
        "raw" => Ok(Format::Raw),
        "viz" if ppl => Ok(Format::Viz),
        _ => Err(name.to_string()),
    }
}
