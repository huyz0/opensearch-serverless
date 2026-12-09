//! The `date` processor, as `ingest-common`'s `DateProcessor` runs it
//! ([ingest-date](../../../../docs/specs/ingest-date/SPEC.md)): UTC only,
//! English only, the default output format only.

use oss_doc::mapping::Formats;
use oss_doc::mapping::json::Json;

use super::compile::{allow, required, text};
use super::run::{find, missing, put};

/// A compiled `date` processor.
#[derive(Debug, Clone)]
pub(crate) struct Date {
    field: String,
    target: String,
    formats: Vec<Formats>,
    /// Per format: `UNIX_MS` reads whole milliseconds only (`Long.parseLong`).
    whole_only: Vec<bool>,
}

const DEFAULT_OUTPUT: &str = "yyyy-MM-dd'T'HH:mm:ss.SSSXXX";

pub(super) fn compile(config: &Json) -> Result<Date, String> {
    let name = "date";
    allow(
        name,
        config,
        &[
            "field",
            "formats",
            "target_field",
            "timezone",
            "locale",
            "output_format",
        ],
    )?;
    for key in ["timezone", "locale", "output_format"] {
        if config.get(key).is_some_and(|v| !matches!(v, Json::Str(_))) {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err(format!("[{key}] of processor [date] must be a string"));
        }
    }
    if !matches!(
        text(config, "timezone"),
        None | Some("UTC" | "Z" | "GMT" | "+00:00" | "+0000" | "+00")
    ) {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("processor [date] runs only timezone UTC".to_owned());
    }
    if !matches!(
        text(config, "locale"),
        None | Some("en" | "ENGLISH" | "en-US" | "en_US")
    ) {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("processor [date] runs only locale en".to_owned());
    }
    if !matches!(text(config, "output_format"), None | Some(DEFAULT_OUTPUT)) {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!(
            "processor [date] runs only output_format [{DEFAULT_OUTPUT}]"
        ));
    }
    let Some(Json::Arr(items)) = config.get("formats") else {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("[formats] required property is missing for processor [date]".to_owned());
    };
    if items.is_empty() {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("[formats] property cannot be empty for processor [date]".to_owned());
    }
    // ALLOC: one entry a format, bounded by the definition (at most 1 MiB).
    let mut formats = Vec::new();
    // ALLOC: one entry a format, bounded by the definition (at most 1 MiB).
    let mut whole_only = Vec::new();
    for item in items {
        let Json::Str(f) = item else {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err("[formats] must be an array of strings".to_owned());
        };
        let pattern = match f.as_str() {
            "ISO8601" => "date_optional_time",
            "UNIX" => "epoch_second",
            "UNIX_MS" => "epoch_millis",
            other => other,
        };
        let Some(parsed) = Formats::parse(pattern) else {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err(format!("processor [date] does not run the format [{f}]"));
        };
        formats.push(parsed);
        whole_only.push(f == "UNIX_MS");
    }
    Ok(Date {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        field: required(name, config, "field")?.to_owned(),
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        target: text(config, "target_field")
            .unwrap_or("@timestamp")
            .to_owned(),
        formats,
        whole_only,
    })
}

pub(super) fn run(step: &Date, doc: &mut Json) -> Result<(), String> {
    let value = find(doc, &step.field).ok_or_else(|| missing(&step.field))?;
    let source = match value {
        // ALLOC: one document field's text; bounded by the source (at most the body limit).
        Json::Null => "null".to_owned(),
        other => other.java_string(),
    };
    let millis = step
        .formats
        .iter()
        .zip(&step.whole_only)
        .find_map(|(f, whole)| {
            (!(*whole && source.contains('.')))
                .then(|| f.parse_millis(&source))
                .flatten()
        });
    let Some(text) = millis.and_then(render) else {
        // ALLOC: one document's working copy or one message; bounded by the source (at most the body limit).
        return Err(format!("unable to parse date [{source}]"));
    };
    put(doc, &step.target, Json::Str(text))
}

/// `yyyy-MM-dd'T'HH:mm:ss.SSSXXX` in UTC, or `None` for a year outside 0 to 9999.
// ARITH: civil-date arithmetic over a day count of at most 1.1e11; values stay far inside i64.
#[allow(clippy::arithmetic_side_effects)]
fn render(millis: i64) -> Option<String> {
    let days = millis.div_euclid(86_400_000);
    let of_day = millis.rem_euclid(86_400_000);
    // Hinnant's `civil_from_days`.
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if !(0..=9999).contains(&year) {
        return None;
    }
    // ALLOC: one 24-byte string a document.
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    ))
}
