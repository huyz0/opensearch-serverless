//! File totals for a snapshot's captured shards, read without collecting file names.

use crate::error::FormatError;
use crate::json::{Reader, Token};

const WHAT: &str = "snapshot record";

/// Visits file counts and recorded sizes of captured shards in selected indices.
/// Old records lacking lengths contribute only their recorded lengths.
///
/// # Errors
///
/// [`FormatError::Corrupt`] if the snapshot or its shard file fields are invalid.
pub fn visit_snapshot_file_totals(
    record: &[u8],
    mut selected: impl FnMut(&str) -> bool,
    mut visit: impl FnMut(&str, u32, u64, u64),
) -> Result<(), FormatError> {
    if record.len() > crate::MAX_SNAPSHOT_RECORD_BYTES {
        return Err(crate::error::corrupt(WHAT, "a record past the size limit"));
    }
    let mut json = Reader::new(record, WHAT);
    json.start_object("a snapshot record is an object")?;
    while let Some(field) = json.next_field()? {
        if field != "indices" {
            json.skip_value()?;
            continue;
        }
        json.start_object("a snapshot's indices are an object")?;
        while let Some(name) = json.next_field()? {
            if !selected(&name) {
                json.skip_value()?;
                continue;
            }
            json.start_object("a snapshot's index entry is an object")?;
            while let Some(field) = json.next_field()? {
                if field == "shards" {
                    shard_totals(&mut json, &name, &mut visit)?;
                } else {
                    json.skip_value()?;
                }
            }
        }
    }
    json.finish()
}

fn shard_totals(
    json: &mut Reader<'_>,
    name: &str,
    visit: &mut impl FnMut(&str, u32, u64, u64),
) -> Result<(), FormatError> {
    if json.expect_token()? != Token::StartArray {
        return Err(json.error("an index's shards are an array"));
    }
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(()),
            Token::StartObject => {}
            _ => return Err(json.error("a captured shard is an object")),
        }
        let mut shard = None;
        let mut files = 0u64;
        let mut bytes = 0u64;
        while let Some(field) = json.next_field()? {
            match field.as_ref() {
                "shard" => {
                    let error =
                        || crate::error::corrupt(WHAT, "a captured shard has no valid number");
                    shard = Some(match json.expect_token()? {
                        Token::Int(value) => u32::try_from(value).map_err(|_| error())?,
                        Token::Str(value) => value.parse().map_err(|_| error())?,
                        _ => return Err(error()),
                    });
                }
                "files" => {
                    json.start_object("a shard's files are an object")?;
                    while json.next_field()?.is_some() {
                        files = files.saturating_add(1);
                        json.skip_value()?;
                    }
                }
                "lengths" => {
                    json.start_object("a shard's file lengths are an object")?;
                    while json.next_field()?.is_some() {
                        let length = match json.expect_token()? {
                            Token::Int(value) => u64::try_from(value).ok(),
                            Token::Str(value) => value.parse().ok(),
                            _ => None,
                        };
                        bytes = bytes.saturating_add(length.ok_or_else(|| {
                            json.error("a shard file's length is not a non-negative number")
                        })?);
                    }
                }
                _ => json.skip_value()?,
            }
        }
        visit(
            name,
            shard.ok_or_else(|| json.error("a captured shard has no number"))?,
            files,
            bytes,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_indices_accept_legacy_string_numbers_and_ignore_other_entries() {
        let record = br#"{
            "indices": {
                "skip": [],
                "kept": {"shards": [
                    {"shard":"2","files":{"a":{},"b":{}},"lengths":{"a":"14","b":6}},
                    {"shard":3,"files":{"c":{}}}
                ]}
            },
            "unknown":{"value":true}
        }"#;
        let mut totals = Vec::new();
        visit_snapshot_file_totals(
            record,
            |name| name == "kept",
            |name, shard, files, bytes| totals.push((name.to_owned(), shard, files, bytes)),
        )
        .expect("legacy and current totals");
        assert_eq!(
            totals,
            [("kept".to_owned(), 2, 2, 20), ("kept".to_owned(), 3, 1, 0)]
        );
    }

    #[test]
    fn malformed_selected_shards_cannot_be_reported_as_empty() {
        for (shards, reason) in [
            (r#"{}"#, "shards are an array"),
            (r#"[false]"#, "captured shard is an object"),
            (r#"[{"shard":false}]"#, "no valid number"),
            (r#"[{"shard":"bad"}]"#, "no valid number"),
            (r#"[{"shard":-1}]"#, "no valid number"),
            (r#"[{"files":{}}]"#, "has no number"),
            (
                r#"[{"shard":0,"lengths":{"a":false}}]"#,
                "non-negative number",
            ),
            (r#"[{"shard":0,"lengths":{"a":-1}}]"#, "non-negative number"),
        ] {
            let record = format!(r#"{{"indices":{{"i":{{"shards":{shards}}}}}}}"#);
            let error = visit_snapshot_file_totals(
                record.as_bytes(),
                |_| true,
                |_, _, _, _| {
                    panic!("invalid shard must not be reported");
                },
            )
            .expect_err("invalid shard");
            assert!(error.to_string().contains(reason), "{error}");
        }
    }
}
