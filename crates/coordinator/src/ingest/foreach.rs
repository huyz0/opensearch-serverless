//! The `foreach` processor, as `ingest-common`'s `ForEachProcessor` runs it
//! ([ingest-foreach](../../../../docs/specs/ingest-foreach/SPEC.md)). Each element is
//! put at `_ingest._value` while the inner processor runs, and the value left
//! there becomes the element of the rewritten list.

use oss_doc::mapping::json::Json;

use super::compile::{allow, flag, processor, required};
use super::run::{Cx, find, kind, missing, run_all};
use super::{MAX_DEPTH, Processor};

/// A compiled `foreach`.
#[derive(Debug, Clone)]
pub(crate) struct Foreach {
    field: String,
    inner: Box<Processor>,
    ignore_missing: bool,
}

pub(super) fn compile(name: &str, config: &Json, depth: usize) -> Result<Foreach, String> {
    allow(name, config, &["field", "processor", "ignore_missing"])?;
    let inner = match config.get("processor") {
        Some(Json::Obj(members)) if members.len() == 1 => {
            if depth >= MAX_DEPTH {
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                return Err("[processor] is nested too deeply".to_owned());
            }
            processor(
                config.get("processor").unwrap_or(&Json::Null),
                depth.saturating_add(1),
            )?
        }
        Some(Json::Obj(_)) => {
            return Err(
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                "[processor] Must specify exactly one processor type".to_owned(),
            );
        }
        Some(_) => {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err("[processor] property isn't a map".to_owned());
        }
        None => {
            return Err(
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                "[processor] required property is missing for processor [foreach]".to_owned(),
            );
        }
    };
    Ok(Foreach {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        field: required(name, config, "field")?.to_owned(),
        // ALLOC: one processor a definition.
        inner: Box::new(inner),
        ignore_missing: flag(config, "ignore_missing", false)?,
    })
}

const META: &str = "_ingest";
const VALUE: &str = "_value";

/// The `_value` member of the working `_ingest` object.
fn value_slot(doc: &mut Json) -> Option<&mut Json> {
    let Json::Obj(members) = doc else {
        return None;
    };
    match members.iter_mut().find(|(k, _)| k == META) {
        Some((_, Json::Obj(meta))) => meta.iter_mut().find(|(k, _)| k == VALUE).map(|(_, v)| v),
        _ => None,
    }
}

/// Takes the `_ingest` member out of the document, if there is one.
fn take_meta(doc: &mut Json) -> Option<Json> {
    let Json::Obj(members) = doc else {
        return None;
    };
    let at = members.iter().position(|(k, _)| k == META)?;
    Some(members.remove(at).1)
}

pub(super) fn run(f: &Foreach, doc: &mut Json, cx: &Cx<'_>) -> Result<(), String> {
    let path = &f.field;
    let items = match find(doc, path) {
        None if f.ignore_missing => return Ok(()),
        None => return Err(missing(path)),
        Some(Json::Null) if f.ignore_missing => return Ok(()),
        // ALLOC: one message.
        Some(Json::Null) => return Err(format!("field [{path}] is null, cannot process it.")),
        // ALLOC: one copy of the list, at most the body limit.
        Some(Json::Arr(items)) => items.clone(),
        Some(other) => {
            // ALLOC: one message.
            return Err(format!(
                "field [{path}] of type [{}] cannot be cast to [java.util.List]",
                kind(other)
            ));
        }
    };
    let saved = take_meta(doc);
    let result = each(f, doc, cx, items);
    take_meta(doc);
    if let (Some(meta), Json::Obj(members)) = (saved, &mut *doc) {
        // ALLOC: the member that was there before, put back.
        members.push((META.to_owned(), meta));
    }
    let rewritten = result?;
    super::run::put(doc, path, Json::Arr(rewritten))
}

fn each(f: &Foreach, doc: &mut Json, cx: &Cx<'_>, items: Vec<Json>) -> Result<Vec<Json>, String> {
    // ALLOC: one element a list item, at most the list.
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Json::Obj(members) = doc {
            // ALLOC: one small object a processor run.
            let meta = Json::Obj(vec![(VALUE.to_owned(), item)]);
            members.push((META.to_owned(), meta));
        }
        let run = run_all(std::slice::from_ref(&*f.inner), doc, cx);
        let value = value_slot(doc).map(|v| std::mem::replace(v, Json::Null));
        take_meta(doc);
        run?;
        if cx.dropped.get() {
            break;
        }
        out.push(value.unwrap_or(Json::Null));
    }
    Ok(out)
}
