//! The `split`, `join`, `json` and `fail` processors, as `ingest-common`'s
//! `SplitProcessor`, `JoinProcessor`, `JsonProcessor` and `FailProcessor`
//! run them ([ingest-split-join-json-fail](../../../../docs/specs/ingest-split-join-json-fail/SPEC.md)).

use oss_doc::mapping::json::{Json, parse};
use regex::Regex;

use super::compile::{allow, flag, plain, required, text};
use super::run::{find, kind, missing, put};

/// One of the four processors, compiled.
#[derive(Debug, Clone)]
pub(crate) enum More {
    Split {
        field: String,
        target: String,
        separator: Regex,
        preserve_trailing: bool,
        ignore_missing: bool,
    },
    Join {
        field: String,
        target: String,
        separator: String,
    },
    Json {
        field: String,
        /// None adds the parsed object's members to the document's root.
        target: Option<String>,
    },
    Fail {
        message: String,
    },
}

/// The longest `join` separator, `fail` message and `split` pattern text a
/// stored definition may carry: each is copied into every document's work.
const TEXT_BYTES: usize = 4 << 10;

/// The most bytes one `join` may write, and the most pieces one `split` may
/// make, so one document's field cannot grow past what its request holds.
const JOIN_BYTES: usize = 8 << 20;
const SPLIT_PIECES: usize = 65_536;

/// The most a compiled separator may take: the pattern is part of a stored
/// definition and is compiled once a pipeline a bulk.
const REGEX_BYTES: usize = 256 << 10;

pub(super) fn compile(name: &str, config: &Json) -> Result<More, String> {
    match name {
        "split" => {
            allow(
                name,
                config,
                &[
                    "field",
                    "separator",
                    "ignore_missing",
                    "preserve_trailing",
                    "target_field",
                ],
            )?;
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            let field = required(name, config, "field")?.to_owned();
            let separator = required(name, config, "separator")?;
            divergent(separator)?;
            let separator = regex::RegexBuilder::new(separator)
                .size_limit(REGEX_BYTES)
                .build()
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                .map_err(|e| format!("[separator] is not a pattern this node runs: {e}"))?;
            if separator.is_match("") {
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                return Err("[separator] must not match the empty string".to_owned());
            }
            Ok(More::Split {
                target: text(config, "target_field").map_or_else(|| field.clone(), str::to_owned),
                field,
                separator,
                preserve_trailing: flag(config, "preserve_trailing", false)?,
                ignore_missing: flag(config, "ignore_missing", false)?,
            })
        }
        "join" => {
            allow(name, config, &["field", "separator", "target_field"])?;
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            let field = required(name, config, "field")?.to_owned();
            Ok(More::Join {
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                separator: short(name, config, "separator")?,
                target: text(config, "target_field").map_or_else(|| field.clone(), str::to_owned),
                field,
            })
        }
        "json" => {
            allow(name, config, &["field", "target_field", "add_to_root"])?;
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            let field = required(name, config, "field")?.to_owned();
            let to_root = flag(config, "add_to_root", false)?;
            let target = text(config, "target_field");
            if to_root && target.is_some() {
                return Err(
                    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                    "[target_field] Cannot set a target field while also setting `add_to_root` to true"
                        .to_owned(),
                );
            }
            Ok(More::Json {
                target: if to_root {
                    None
                } else {
                    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                    Some(target.map_or_else(|| field.clone(), str::to_owned))
                },
                field,
            })
        }
        _ => {
            allow(name, config, &["message"])?;
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            let message = short(name, config, "message")?;
            plain(name, &Json::Str(message.clone()))?;
            Ok(More::Fail { message })
        }
    }
}

/// A required string property, empty allowed, at most [`TEXT_BYTES`].
fn short(name: &str, config: &Json, key: &str) -> Result<String, String> {
    let Some(value) = text(config, key) else {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!(
            "[{key}] required property is missing for processor [{name}]"
        ));
    };
    if value.len() > TEXT_BYTES {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!(
            "[{key}] of processor [{name}] is over {TEXT_BYTES} bytes"
        ));
    }
    // ALLOC: compiled once a pipeline a bulk; bounded by TEXT_BYTES.
    Ok(value.to_owned())
}

/// Refuses a `split` pattern the `regex` crate would run differently from
/// `java.util.regex` without failing: inline flag groups, `\v` and word
/// boundaries.
fn divergent(pattern: &str) -> Result<(), String> {
    if pattern.len() > TEXT_BYTES {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!("[separator] is over {TEXT_BYTES} bytes"));
    }
    let flagged = pattern
        .match_indices("(?")
        .any(|(i, _)| !pattern[i..].starts_with("(?:"));
    if flagged || pattern.contains("\\v") || pattern.contains("\\b") || pattern.contains("\\B") {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(
            "[separator] is not a pattern this node runs: inline flags, \\v and word boundaries differ from Java's".to_owned(),
        );
    }
    Ok(())
}

pub(super) fn run(step: &More, doc: &mut Json) -> Result<(), String> {
    match step {
        More::Fail { message } => Err(message.clone()),
        More::Split {
            field,
            target,
            separator,
            preserve_trailing,
            ignore_missing,
        } => {
            let value = match find(doc, field) {
                None if *ignore_missing => return Ok(()),
                None => return Err(missing(field)),
                Some(Json::Null) if *ignore_missing => return Ok(()),
                // ALLOC: one message.
                Some(Json::Null) => return Err(format!("field [{field}] is null, cannot split.")),
                Some(Json::Str(s)) => s,
                Some(other) => {
                    // ALLOC: one message.
                    return Err(format!(
                        "field [{field}] of type [{}] cannot be cast to [java.lang.String]",
                        kind(other)
                    ));
                }
            };
            if separator.find_iter(value).take(SPLIT_PIECES).count() >= SPLIT_PIECES {
                // ALLOC: one message.
                return Err(format!(
                    "field [{field}] splits into more than {SPLIT_PIECES} pieces"
                ));
            }
            // ALLOC: one document's pieces, at most SPLIT_PIECES and the field's length.
            let mut parts: Vec<&str> = separator.split(value).collect();
            if !*preserve_trailing && parts.len() > 1 {
                while parts.last().is_some_and(|p| p.is_empty()) {
                    parts.pop();
                }
            }
            // ALLOC: one document's pieces, as above.
            let list = Json::Arr(parts.into_iter().map(|p| Json::Str(p.to_owned())).collect());
            put(doc, target, list)
        }
        More::Join {
            field,
            target,
            separator,
        } => {
            let items = match find(doc, field) {
                None => return Err(missing(field)),
                // ALLOC: one message.
                Some(Json::Null) => return Err(format!("field [{field}] is null, cannot join.")),
                Some(Json::Arr(items)) => items,
                Some(other) => {
                    // ALLOC: one message.
                    return Err(format!(
                        "field [{field}] of type [{}] cannot be cast to [java.util.List]",
                        kind(other)
                    ));
                }
            };
            // ALLOC: one joined string, cut off at JOIN_BYTES.
            let mut out = String::new();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(separator);
                }
                if matches!(item, Json::Null) {
                    // ALLOC: one message.
                    return Err(format!("field [{field}] holds a null, cannot join."));
                }
                out.push_str(&item.java_string());
                if out.len() > JOIN_BYTES {
                    // ALLOC: one message.
                    return Err(format!("field [{field}] joins to over {JOIN_BYTES} bytes"));
                }
            }
            put(doc, target, Json::Str(out))
        }
        More::Json { field, target } => {
            let found = match target {
                // The root form reads the literal top-level key, as `ctx.get` does.
                None => match doc {
                    Json::Obj(members) => members.iter().find(|(k, _)| k == field).map(|(_, v)| v),
                    _ => None,
                },
                Some(_) => match find(doc, field) {
                    None => return Err(missing(field)),
                    some => some,
                },
            };
            // ALLOC: one copy of the field; bounded by the source.
            let source = match found {
                None | Some(Json::Null) => "null".to_owned(),
                Some(Json::Str(s)) => s.clone(),
                // Java parses `toString()`: a map or list prints as text that is not JSON.
                Some(other) => other.java_string(),
            };
            let value = if source.trim().is_empty() {
                Json::Null
            } else {
                // ALLOC: one parsed value; bounded by the source.
                parse(source.as_bytes())
                    .map_err(|e| format!("cannot parse the JSON in [{field}]: {e}"))?
            };
            match target {
                Some(target) => put(doc, target, value),
                None => {
                    let Json::Obj(members) = value else {
                        // ALLOC: one message.
                        return Err("cannot add non-map fields to root of document".to_owned());
                    };
                    for (key, member) in members {
                        put_root(doc, key, member);
                    }
                    Ok(())
                }
            }
        }
    }
}

fn put_root(doc: &mut Json, key: String, value: Json) {
    if let Json::Obj(members) = doc {
        match members.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            // ALLOC: one member of the parsed value; bounded by the source.
            None => members.push((key, value)),
        }
    }
}
