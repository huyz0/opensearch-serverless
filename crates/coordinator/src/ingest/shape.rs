//! The `copy`, `sort` and `bytes` processors, as `ingest-common`'s
//! `CopyProcessor`, `SortProcessor` and `BytesProcessor` run them
//! ([ingest-copy-sort-bytes](../../../../docs/specs/ingest-copy-sort-bytes/SPEC.md)).

use std::cmp::Ordering;

use oss_doc::mapping::json::{Json, is_integral};

use super::compile::{allow, flag, plain, required, text};
use super::run::{find, kind, missing, put, take};

/// One of the three processors, compiled.
#[derive(Debug, Clone)]
pub(crate) enum Shape {
    Copy {
        source: String,
        target: String,
        ignore_missing: bool,
        remove_source: bool,
        override_target: bool,
    },
    Sort {
        field: String,
        target: String,
        descending: bool,
    },
    Bytes {
        field: String,
        target: String,
        ignore_missing: bool,
    },
}

/// The setting name `ByteSizeValue` reports in its messages for this processor.
const SETTING: &str = "Ingest Field";

pub(super) fn compile(name: &str, config: &Json) -> Result<Shape, String> {
    match name {
        "copy" => {
            allow(
                name,
                config,
                &[
                    "source_field",
                    "target_field",
                    "ignore_missing",
                    "remove_source",
                    "override_target",
                ],
            )?;
            plain(name, config)?;
            Ok(Shape::Copy {
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                source: required(name, config, "source_field")?.to_owned(),
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                target: required(name, config, "target_field")?.to_owned(),
                ignore_missing: flag(config, "ignore_missing", false)?,
                remove_source: flag(config, "remove_source", false)?,
                override_target: flag(config, "override_target", false)?,
            })
        }
        "sort" => {
            allow(name, config, &["field", "order", "target_field"])?;
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            let field = required(name, config, "field")?.to_owned();
            let descending = match config.get("order") {
                None => false,
                Some(Json::Str(o)) if o == "asc" => false,
                Some(Json::Str(o)) if o == "desc" => true,
                Some(Json::Str(o)) => {
                    return Err(
                        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                        format!(
                            "[order] Sort direction [{o}] not recognized. Valid values are: [asc, desc]"
                        ),
                    );
                }
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                Some(_) => return Err("[order] property isn't a string".to_owned()),
            };
            Ok(Shape::Sort {
                target: text(config, "target_field").map_or_else(|| field.clone(), str::to_owned),
                field,
                descending,
            })
        }
        _ => {
            allow(name, config, &["field", "target_field", "ignore_missing"])?;
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            let field = required(name, config, "field")?.to_owned();
            Ok(Shape::Bytes {
                target: text(config, "target_field").map_or_else(|| field.clone(), str::to_owned),
                field,
                ignore_missing: flag(config, "ignore_missing", false)?,
            })
        }
    }
}

pub(super) fn run(shape: &Shape, doc: &mut Json) -> Result<(), String> {
    match shape {
        Shape::Copy {
            source,
            target,
            ignore_missing,
            remove_source,
            override_target,
        } => copy(
            doc,
            source,
            target,
            *ignore_missing,
            *remove_source,
            *override_target,
        ),
        Shape::Sort {
            field,
            target,
            descending,
        } => sort(doc, field, target, *descending),
        Shape::Bytes {
            field,
            target,
            ignore_missing,
        } => bytes(doc, field, target, *ignore_missing),
    }
}

fn copy(
    doc: &mut Json,
    source: &str,
    target: &str,
    ignore_missing: bool,
    remove_source: bool,
    override_target: bool,
) -> Result<(), String> {
    // ALLOC: one document's working copy of a value; bounded by the source (at most the body limit).
    let Some(value) = find(doc, source).cloned() else {
        return if ignore_missing {
            Ok(())
        } else {
            // ALLOC: one message.
            Err(format!("source field [{source}] doesn't exist"))
        };
    };
    if source == target {
        // ALLOC: one message.
        return Err("source field path and target field path cannot be same".to_owned());
    }
    if !override_target && find(doc, target).is_some_and(|v| *v != Json::Null) {
        // ALLOC: one message.
        return Err(format!("target field [{target}] already exists"));
    }
    put(doc, target, value)?;
    if remove_source {
        take(doc, source);
    }
    Ok(())
}

fn sort(doc: &mut Json, field: &str, target: &str, descending: bool) -> Result<(), String> {
    let Some(value) = find(doc, field) else {
        return Err(missing(field));
    };
    let Json::Arr(items) = value else {
        return Err(if *value == Json::Null {
            // ALLOC: one message.
            format!("field [{field}] is null, cannot sort.")
        } else {
            // ALLOC: one message.
            format!(
                "field [{field}] of type [{}] cannot be cast to [java.util.List]",
                kind(value)
            )
        });
    };
    if items.len() < 2 {
        // ALLOC: one document's working copy of a list; bounded by the source (at most the body limit).
        let same = value.clone();
        return put(doc, target, same);
    }
    // ALLOC: one document's working copy of a list; bounded by the source (at most the body limit).
    let mut keyed = items
        .iter()
        .map(|i| key(i).map(|k| (k, i.clone())))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some((first, _)) = keyed.first()
        && keyed
            .iter()
            .any(|(k, _)| std::mem::discriminant(k) != std::mem::discriminant(first))
    {
        // ALLOC: one message.
        return Err("cannot sort values of different types".to_owned());
    }
    keyed.sort_by(|(a, _), (b, _)| {
        let order = a.compare(b);
        if descending { order.reverse() } else { order }
    });
    // ALLOC: the sorted list, as long as its source (at most the body limit).
    let sorted = keyed.into_iter().map(|(_, v)| v).collect();
    put(doc, target, Json::Arr(sorted))
}

/// What `Collections.sort` compares: Jackson reads an integer as an `Integer`
/// or a `Long`, a fraction as a `Double`, and only equal classes compare.
enum Key<'a> {
    Text(&'a str),
    Int(i32),
    Long(i64),
    Double(f64),
    Bool(bool),
}

impl Key<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Key::Text(a), Key::Text(b)) => a.encode_utf16().cmp(b.encode_utf16()),
            (Key::Int(a), Key::Int(b)) => a.cmp(b),
            (Key::Long(a), Key::Long(b)) => a.cmp(b),
            (Key::Double(a), Key::Double(b)) => a.total_cmp(b),
            (Key::Bool(a), Key::Bool(b)) => a.cmp(b),
            _ => Ordering::Equal,
        }
    }
}

fn key(value: &Json) -> Result<Key<'_>, String> {
    match value {
        Json::Str(s) => Ok(Key::Text(s)),
        Json::Bool(b) => Ok(Key::Bool(*b)),
        Json::Num(n) if is_integral(n) => {
            let n = n.trim_start_matches('+');
            n.parse::<i32>().map(Key::Int).or_else(|_| {
                n.parse::<i64>()
                    .map(Key::Long)
                    // ALLOC: one message.
                    .map_err(|_| "cannot sort numbers beyond a long".to_owned())
            })
        }
        Json::Num(n) => n
            .parse::<f64>()
            .map(Key::Double)
            // ALLOC: one message.
            .map_err(|_| format!("cannot sort the number [{n}]")),
        // ALLOC: one message.
        _ => Err("cannot sort values that are null, lists or objects".to_owned()),
    }
}

fn bytes(doc: &mut Json, field: &str, target: &str, ignore_missing: bool) -> Result<(), String> {
    let Some(value) = find(doc, field) else {
        return if ignore_missing {
            Ok(())
        } else {
            Err(missing(field))
        };
    };
    // ALLOC: one number's text.
    let size = |s: &str| parse_bytes(s).map(|n| Json::Num(n.to_string()));
    let out = match value {
        Json::Null if ignore_missing => return Ok(()),
        // ALLOC: one message.
        Json::Null => return Err(format!("field [{field}] is null, cannot process it.")),
        Json::Str(s) => size(s)?,
        Json::Arr(items) => Json::Arr(
            items
                .iter()
                .map(|i| match i {
                    Json::Str(s) => size(s),
                    // ALLOC: one message.
                    other => Err(format!(
                        "value [{}] of type [{}] in list field [{field}] cannot be cast to [java.lang.String]",
                        other.java_string(),
                        kind(other)
                    )),
                })
                // ALLOC: one document's working copy of a list; bounded by the source (at most the body limit).
                .collect::<Result<_, _>>()?,
        ),
        other => {
            // ALLOC: one message.
            return Err(format!(
                "field [{field}] of type [{}] cannot be cast to [java.lang.String]",
                kind(other)
            ));
        }
    };
    put(doc, target, out)
}

/// The unit suffixes `ByteSizeValue.parseBytesSizeValue` knows, with the power
/// of 1024 each one multiplies by.
const UNITS: [(&str, u32); 10] = [
    ("k", 1),
    ("kb", 1),
    ("m", 2),
    ("mb", 2),
    ("g", 3),
    ("gb", 3),
    ("t", 4),
    ("tb", 4),
    ("p", 5),
    ("pb", 5),
];

/// `ByteSizeValue.parseBytesSizeValue(value, null, "Ingest Field").getBytes()`.
fn parse_bytes(initial: &str) -> Result<i64, String> {
    let lower = initial.to_lowercase();
    let lower = lower.trim();
    for (suffix, power) in UNITS {
        if let Some(number) = lower.strip_suffix(suffix) {
            return with_unit(initial, number.trim(), power);
        }
    }
    if let Some(number) = lower.strip_suffix('b') {
        let number = number.trim();
        // ALLOC: one message.
        let n: i64 = number
            .parse()
            .map_err(|_| format!("For input string: \"{number}\""))?;
        return if n < -1 {
            // ALLOC: one message.
            Err(format!("Values less than -1 bytes are not supported: {n}b"))
        } else {
            Ok(n)
        };
    }
    match lower {
        "-1" => Ok(-1),
        "0" => Ok(0),
        // ALLOC: one message.
        _ => Err(format!(
            "failed to parse setting [{SETTING}] with value [{initial}] as a size in bytes: unit is missing or unrecognized"
        )),
    }
}

fn with_unit(initial: &str, number: &str, power: u32) -> Result<i64, String> {
    // ALLOC: one message.
    let refused =
        || format!("failed to parse setting [{SETTING}] with value [{initial}] as a size in bytes");
    let Ok(n) = number.parse::<i64>() else {
        return Err(if number.parse::<f64>().is_ok() {
            // ALLOC: one message.
            format!(
                "Failed to parse bytes value [{initial}]. Fractional bytes values have been deprecated since Legacy 6.2. Use non-fractional bytes values instead: found for setting [{SETTING}]"
            )
        } else {
            // ALLOC: one message.
            format!("failed to parse [{initial}]")
        });
    };
    let unit = 1024_i64.pow(power);
    if n < -1 {
        return Err(refused());
    }
    n.checked_mul(unit).ok_or_else(refused)
}
