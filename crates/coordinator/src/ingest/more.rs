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
                separator: required(name, config, "separator")?.to_owned(),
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
            let message = required(name, config, "message")?.to_owned();
            plain(name, &Json::Str(message.clone()))?;
            Ok(More::Fail { message })
        }
    }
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
            // ALLOC: one document's pieces; bounded by the field's length.
            let mut parts: Vec<&str> = if separator.is_match(value) {
                separator.split(value).collect()
            } else {
                // ALLOC: one piece an element, bounded by the field's length.
                vec![value.as_str()]
            };
            if !*preserve_trailing && separator.is_match(value) {
                while parts.last().is_some_and(|p| p.is_empty()) {
                    parts.pop();
                }
            }
            // ALLOC: one document's pieces; bounded by the field's length.
            let list = Json::Arr(parts.into_iter().map(|p| Json::Str(p.to_owned())).collect());
            put(doc, target, list)
        }
        More::Join {
            field,
            target,
            separator,
        } => {
            let items = match find(doc, field) {
                // ALLOC: one message.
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
            // ALLOC: one joined string; bounded by the list.
            let mut out = String::new();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(separator);
                }
                match item {
                    Json::Str(s) | Json::Num(s) => out.push_str(s),
                    Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                    Json::Null => out.push_str("null"),
                    Json::Arr(_) | Json::Obj(_) => {
                        // ALLOC: one message.
                        return Err(format!(
                            "field [{field}] holds an object or a list, which this node does not join"
                        ));
                    }
                }
            }
            put(doc, target, Json::Str(out))
        }
        More::Json { field, target } => {
            let source = match find(doc, field) {
                // ALLOC: one copy of the field; bounded by the source.
                None | Some(Json::Null) => "null".to_owned(),
                Some(Json::Str(s)) => s.clone(),
                Some(other) => other.to_json(),
            };
            // ALLOC: one parsed value; bounded by the source.
            let value = parse(source.as_bytes()).map_err(|e| e.to_string())?;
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
            None => members.push((key, value)),
        }
    }
}
