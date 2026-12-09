//! The `grok` processor, as `ingest-common`'s `GrokProcessor` runs it
//! ([ingest-grok](../../../../docs/specs/ingest-grok/SPEC.md)).
//!
//! The expression is expanded against the library's pattern bank and the
//! definitions of the processor, then matched by Oniguruma, the engine the
//! library's Joni ports. Matching is bounded by an engine retry limit and a
//! stack limit, which stand where the library's watchdog timer does.

use std::collections::HashMap;
use std::sync::Arc;

use onig::{MatchParam, Regex, RegexOptions, Region, SearchOptions, Syntax};
use oss_doc::mapping::json::{Json, java_double};

use super::compile::{allow, flag, required};
use super::grok_expand::{GROUP, Label, builtin, expand};
use super::run::{find, kind, missing, put};

/// The most patterns, and the most pattern definitions, a processor takes.
const MAX_LISTED: usize = 256;
/// The most bytes one pattern or one definition may take.
const TEXT_BYTES: usize = 8 << 10;
/// The engine's cap on backtracking steps and on its stack, one match.
const RETRY_LIMIT: u32 = 1_000_000;
const STACK_LIMIT: u32 = 8 << 20;

/// A compiled `grok` processor.
#[derive(Clone)]
pub(crate) struct Grok {
    field: String,
    ignore_missing: bool,
    regex: Arc<Regex>,
    captures: Arc<[Capture]>,
}

impl std::fmt::Debug for Grok {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grok")
            .field("field", &self.field)
            .field("captures", &self.captures.len())
            .finish_non_exhaustive()
    }
}

/// One output field and the groups that can hold its text.
#[derive(Debug)]
struct Capture {
    label: Label,
    groups: Vec<u32>,
}

pub(super) fn compile(config: &Json) -> Result<Grok, String> {
    allow(
        "grok",
        config,
        &[
            "field",
            "patterns",
            "pattern_definitions",
            "ignore_missing",
            "trace_match",
            "capture_all_matches",
        ],
    )?;
    for refused in ["trace_match", "capture_all_matches"] {
        if flag(config, refused, false)? {
            // ALLOC: compile error path; one message.
            return Err(format!(
                "processor [grok] does not run [{refused}] set to true on this node"
            ));
        }
    }
    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
    let field = required("grok", config, "field")?.to_owned();
    let patterns = patterns(config)?;
    let custom = definitions(config)?;
    let combined = if let [only] = patterns.as_slice() {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        (*only).to_owned()
    } else {
        // ALLOC: compiled once a pipeline a bulk; bounded by MAX_LISTED patterns of TEXT_BYTES.
        patterns
            .iter()
            .map(|p| format!("(?:{p})"))
            .collect::<Vec<_>>()
            .join("|")
    };
    let invalid = |why: String| {
        // ALLOC: compile error path; one message.
        format!(
            "[patterns] Invalid regex pattern found in: [{}]. {why}",
            patterns.join(", ")
        )
    };
    let bank = |name: &str| {
        custom
            .get(name)
            .map(String::as_str)
            .or_else(|| builtin().get(name).copied())
    };
    let expanded = expand(&combined, &bank).map_err(&invalid)?;
    let regex = Regex::with_options(
        &expanded.pattern,
        RegexOptions::REGEX_OPTION_NONE,
        Syntax::ruby(),
    )
    // ALLOC: compile error path; one message.
    .map_err(|e| invalid(e.to_string()))?;
    // ALLOC: compiled once a pipeline a bulk; one entry a named group of the pattern.
    let mut captures = Vec::new();
    regex.foreach_name(|name, groups| {
        let label = name
            .strip_prefix(GROUP)
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| expanded.labels.get(n).cloned())
            .unwrap_or_else(|| Label {
                // ALLOC: compiled once a pipeline a bulk; one name a named group.
                name: name.to_owned(),
                kind: String::new(),
            });
        captures.push(Capture {
            label,
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            groups: groups.to_vec(),
        });
        true
    });
    captures.sort_by_key(|c| c.groups.first().copied());
    Ok(Grok {
        field,
        ignore_missing: flag(config, "ignore_missing", false)?,
        regex: Arc::new(regex),
        captures: captures.into(),
    })
}

fn bounded<'a>(what: &str, text: &'a str) -> Result<&'a str, String> {
    if text.len() > TEXT_BYTES {
        // ALLOC: compile error path; one message.
        return Err(format!("[{what}] is over {TEXT_BYTES} bytes"));
    }
    Ok(text)
}

fn patterns(config: &Json) -> Result<Vec<&str>, String> {
    let Some(Json::Arr(items)) = config.get("patterns") else {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("[patterns] required property is missing for processor [grok]".to_owned());
    };
    if items.is_empty() {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("[patterns] List of patterns must not be empty".to_owned());
    }
    if items.len() > MAX_LISTED {
        // ALLOC: compile error path; one message.
        return Err(format!("[patterns] holds more than {MAX_LISTED} patterns"));
    }
    items
        .iter()
        .map(|i| match i {
            Json::Str(s) => bounded("patterns", s),
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            _ => Err("[patterns] must be a list of strings".to_owned()),
        })
        // ALLOC: compiled once a pipeline a bulk; at most MAX_LISTED entries.
        .collect()
}

fn definitions(config: &Json) -> Result<HashMap<String, String>, String> {
    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
    let mut custom = HashMap::new();
    match config.get("pattern_definitions") {
        None | Some(Json::Null) => {}
        Some(Json::Obj(members)) => {
            if members.len() > MAX_LISTED {
                // ALLOC: compile error path; one message.
                return Err(format!(
                    "[pattern_definitions] holds more than {MAX_LISTED} definitions"
                ));
            }
            for (name, value) in members {
                let Json::Str(text) = value else {
                    // ALLOC: compile error path; one message.
                    return Err(format!(
                        "[pattern_definitions] the definition of [{name}] must be a string"
                    ));
                };
                // ALLOC: compiled once a pipeline a bulk; at most MAX_LISTED entries of TEXT_BYTES.
                custom.insert(
                    name.clone(),
                    bounded("pattern_definitions", text)?.to_owned(),
                );
            }
        }
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        Some(_) => return Err("[pattern_definitions] must be an object".to_owned()),
    }
    Ok(custom)
}

pub(super) fn run(grok: &Grok, doc: &mut Json) -> Result<(), String> {
    let text = match find(doc, &grok.field) {
        Some(Json::Null) | None if grok.ignore_missing => return Ok(()),
        None => return Err(missing(&grok.field)),
        Some(Json::Null) => {
            // ALLOC: error path; one message.
            return Err(format!(
                "field [{}] is null, cannot process it.",
                grok.field
            ));
        }
        Some(Json::Str(text)) => text.clone(),
        Some(other) => {
            // ALLOC: error path; one message.
            return Err(format!(
                "field [{}] of type [{}] cannot be cast to [java.lang.String]",
                grok.field,
                kind(other)
            ));
        }
    };
    let mut region = Region::new();
    let mut param = MatchParam::default();
    param.set_retry_limit_in_match(RETRY_LIMIT);
    param.set_match_stack_limit(STACK_LIMIT);
    let found = grok
        .regex
        .search_with_param(
            text.as_str(),
            0,
            text.len(),
            SearchOptions::SEARCH_OPTION_NONE,
            Some(&mut region),
            param,
        )
        // ALLOC: error path; one message.
        .map_err(|e| format!("grok pattern matching failed: {}", e.description()))?;
    if found.is_none() {
        // ALLOC: error path; one message.
        return Err(format!(
            "Provided Grok expressions do not match field value: [{text}]"
        ));
    }
    for capture in grok.captures.iter() {
        let Some((from, to)) = capture
            .groups
            .iter()
            .find_map(|g| region.pos(usize::try_from(*g).ok()?))
        else {
            continue;
        };
        let piece = text.get(from..to).unwrap_or_default();
        put(doc, &capture.label.name, typed(piece, &capture.label.kind)?)?;
    }
    Ok(())
}

/// `piece` converted the way the library's extracter of type `kind` does.
fn typed(piece: &str, kind: &str) -> Result<Json, String> {
    // ALLOC: error path; one message.
    let bad = || format!("For input string: \"{piece}\"");
    Ok(match kind {
        "int" => Json::Num(piece.parse::<i32>().map_err(|_| bad())?.to_string()),
        // ALLOC: one document's work; bounded by the source (at most the body limit).
        "long" => Json::Num(piece.parse::<i64>().map_err(|_| bad())?.to_string()),
        "float" => {
            let v = piece.trim().parse::<f32>().map_err(|_| bad())?;
            if !v.is_finite() {
                return Err(bad());
            }
            // The shortest text of the float, read back as a double, prints as Java prints the float.
            // ALLOC: one document's work; bounded by the source (at most the body limit).
            Json::Num(java_double(
                v.to_string().parse::<f64>().map_err(|_| bad())?,
            ))
        }
        "double" => {
            let v = piece.trim().parse::<f64>().map_err(|_| bad())?;
            if !v.is_finite() {
                return Err(bad());
            }
            Json::Num(java_double(v))
        }
        "boolean" => Json::Bool(piece.eq_ignore_ascii_case("true")),
        // ALLOC: one document's working copy; bounded by the source (at most the body limit).
        _ => Json::Str(piece.to_owned()),
    })
}
