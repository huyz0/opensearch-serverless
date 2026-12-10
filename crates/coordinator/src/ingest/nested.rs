//! The `pipeline` processor, as the server's `PipelineProcessor` runs it
//! ([ingest-pipeline](../../../../docs/specs/ingest-pipeline/SPEC.md)): the
//! named stored pipeline runs over the same document, inside the one that
//! names it.

use oss_doc::mapping::json::Json;

use super::compile::{allow, plain, required};
use super::run::Cx;

/// The most pipelines that may be running inside one another.
const MAX_NESTED: usize = 32;

/// A compiled `pipeline`.
#[derive(Debug, Clone)]
pub(crate) struct Nested {
    name: String,
}

pub(super) fn compile(kind: &str, config: &Json) -> Result<Nested, String> {
    allow(kind, config, &["name"])?;
    let name = required(kind, config, "name")?;
    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
    plain(kind, &Json::Str(name.to_owned())).map(|()| Nested {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        name: name.to_owned(),
    })
}

pub(super) fn run(nested: &Nested, doc: &mut Json, cx: &Cx<'_>) -> Result<(), String> {
    let name = &nested.name;
    let Some(found) = cx.pipelines.get(name) else {
        // ALLOC: error path; one message.
        return Err(format!(
            "Pipeline processor configured for non-existent pipeline [{name}]"
        ));
    };
    let pipeline = found?;
    {
        let mut stack = cx.stack.borrow_mut();
        if stack.contains(name) {
            // ALLOC: error path; one message.
            return Err(format!("Cycle detected for pipeline: {name}"));
        }
        if stack.len() >= MAX_NESTED {
            // ALLOC: error path; one message.
            return Err(format!(
                "pipelines are nested more than {MAX_NESTED} deep at [{name}]"
            ));
        }
        // ALLOC: one entry a pipeline being run, at most MAX_NESTED.
        stack.push(name.clone());
    }
    let result = pipeline.apply(doc, cx);
    cx.stack.borrow_mut().pop();
    result
}
