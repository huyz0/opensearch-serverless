//! Ingest pipelines: compiled from a stored definition and run over one
//! document's source.
//!
//! The processors are the ones of the ingest-common module with the options
//! they take here; an option this engine does not run is refused when the
//! pipeline is compiled, so a stored pipeline never silently ignores part of
//! itself. Fields are dotted paths into nested objects.

use std::net::IpAddr;

use oss_doc::mapping::json::{Json, parse};

/// What a lookup knew of an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeoAnswer {
    /// The `(field, value)` pairs of the range holding the address.
    Found(Vec<(String, String)>),
    /// No range holds it.
    NotFound,
    /// The request had already looked up all it may; the document gets nothing.
    Skipped,
}

/// The address lookup the `ip2geo` processor runs against; the node
/// supplies the one that reads the datasources.
pub trait GeoLookup {
    /// Looks `addr` up in the datasource named `datasource`.
    ///
    /// # Errors
    ///
    /// The reason it cannot be answered: the datasource does not exist, or
    /// its table could not be read.
    fn lookup(&self, datasource: &str, addr: IpAddr) -> Result<GeoAnswer, String>;
}

/// The lookup of a run that has none: every datasource is missing.
struct NoGeo;

impl GeoLookup for NoGeo {
    fn lookup(&self, datasource: &str, _addr: IpAddr) -> Result<GeoAnswer, String> {
        // ALLOC: error path; one message.
        Err(format!("datasource [{datasource}] does not exist"))
    }
}

/// The processors a pipeline may name.
pub const PROCESSORS: &[&str] = &[
    "append",
    "bytes",
    "convert",
    "copy",
    "csv",
    "date",
    "dissect",
    "drop",
    "fail",
    "foreach",
    "grok",
    "gsub",
    "ip2geo",
    "join",
    "json",
    "kv",
    "lowercase",
    "pipeline",
    "remove",
    "rename",
    "set",
    "sort",
    "split",
    "trim",
    "uppercase",
    "urldecode",
];

/// The text of the error `run`, `run_with` and `run_in` answer for a document a
/// `drop` processor ended: not a failure, a document that is not indexed.
pub const DROPPED: &str = "the pipeline dropped the document";

/// The deepest `on_failure` nesting.
const MAX_DEPTH: usize = 8;

/// Options every processor takes.
const COMMON: &[&str] = &["tag", "description", "ignore_failure", "on_failure", "if"];

/// The stored pipelines a `pipeline` processor may run.
pub trait Pipelines {
    /// The pipeline stored under `name`: `None` when there is none, and the
    /// reason when it cannot be compiled.
    fn get(&self, name: &str) -> Option<Result<std::sync::Arc<Pipeline>, String>>;
}

/// No stored pipelines: a `pipeline` processor finds none.
struct NoPipelines;

impl Pipelines for NoPipelines {
    fn get(&self, _name: &str) -> Option<Result<std::sync::Arc<Pipeline>, String>> {
        None
    }
}

/// A compiled pipeline.
#[derive(Debug, Clone)]
pub struct Pipeline {
    processors: Vec<Processor>,
    on_failure: Vec<Processor>,
}

mod compile;
mod csv;
mod date;
mod dissect;
mod foreach;
mod grok;
mod grok_expand;

/// The fixed pattern bank used by the Grok processor before local overrides.
pub fn grok_patterns() -> &'static std::collections::HashMap<&'static str, &'static str> {
    grok_expand::builtin()
}
mod gsub;
mod kv;
mod more;
mod nested;
mod run;
pub(crate) mod script;
mod shape;

#[derive(Debug, Clone)]
pub(super) struct Processor {
    pub(super) step: Step,
    /// The `if` condition; the processor runs only when it answers true.
    pub(super) cond: Option<lucene_painless::ingest::Condition>,
    pub(super) ignore_failure: bool,
    pub(super) on_failure: Vec<Processor>,
}

#[derive(Debug, Clone)]
pub(super) enum Step {
    Set {
        field: String,
        value: Json,
        overwrite: bool,
        ignore_empty: bool,
    },
    Remove {
        fields: Vec<String>,
        ignore_missing: bool,
    },
    Rename {
        field: String,
        target: String,
        ignore_missing: bool,
    },
    Text {
        field: String,
        target: String,
        ignore_missing: bool,
        op: TextOp,
    },
    Append {
        field: String,
        values: Vec<Json>,
        allow_duplicates: bool,
    },
    Convert {
        field: String,
        target: String,
        ignore_missing: bool,
        to: Type,
    },
    Script(script::Script),
    /// Ends the document's run: it is not indexed.
    Drop,
    More(more::More),
    Date(date::Date),
    Dissect(dissect::Dissect),
    Foreach(foreach::Foreach),
    Pipeline(nested::Nested),
    Grok(grok::Grok),
    Csv(csv::Csv),
    Shape(shape::Shape),
    Kv(kv::Kv),
    Ip2Geo {
        field: String,
        target: String,
        datasource: String,
        properties: Option<Vec<String>>,
        ignore_missing: bool,
    },
}

#[derive(Debug, Clone)]
pub(super) enum TextOp {
    Lower,
    Upper,
    Trim,
    UrlDecode,
    Gsub(gsub::Gsub),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Type {
    Integer,
    Long,
    Float,
    Double,
    Boolean,
    Text,
}

impl Pipeline {
    /// Compiles a stored definition.
    ///
    /// # Errors
    ///
    /// The reason a definition cannot be run: not an object, no
    /// `processors`, a processor of a type or with an option this engine does
    /// not run, or a field it requires missing.
    pub fn compile(definition: &[u8]) -> Result<Self, String> {
        let Ok(parsed @ Json::Obj(_)) = parse(definition) else {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err("the pipeline is not a JSON object".to_owned());
        };
        let processors = compile::list(
            parsed
                .get("processors")
                .ok_or("[processors] required property is missing")?,
            0,
        )?;
        let on_failure = match parsed.get("on_failure") {
            Some(handlers) => compile::list(handlers, 1)?,
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            None => Vec::new(),
        };
        Ok(Self {
            processors,
            on_failure,
        })
    }

    /// Runs the pipeline over a document's source and answers the new source.
    ///
    /// # Errors
    ///
    /// The reason the document failed: a source that is not an object, or a
    /// processor that failed with no `on_failure` or `ignore_failure` to
    /// take it.
    pub fn run(&self, source: &[u8]) -> Result<Vec<u8>, String> {
        self.run_with(source, &NoGeo)
    }

    /// Runs the pipeline as [`Pipeline::run`] does, with `geo` answering the
    /// `ip2geo` processors.
    ///
    /// # Errors
    ///
    /// As [`Pipeline::run`].
    pub fn run_with(&self, source: &[u8], geo: &dyn GeoLookup) -> Result<Vec<u8>, String> {
        let Ok(mut doc @ Json::Obj(_)) = parse(source) else {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err("the document source is not a JSON object".to_owned());
        };
        let cx = run::Cx {
            geo,
            pipelines: &NoPipelines,
            // ALLOC: empty until a pipeline processor pushes, at most the nesting bound.
            stack: std::cell::RefCell::new(Vec::new()),
            dropped: std::cell::Cell::new(false),
        };
        self.apply(&mut doc, &cx)?;
        if cx.dropped.get() {
            // ALLOC: one short message, only for a dropped document.
            return Err(DROPPED.to_owned());
        }
        Ok(doc.to_json().into_bytes())
    }

    /// Runs the pipeline as [`Pipeline::run_with`] does, and lets a `pipeline`
    /// processor run the stored pipelines `pipelines` answers for. `own` is
    /// the id this pipeline is stored under, so one that calls itself is a
    /// cycle at once.
    ///
    /// # Errors
    ///
    /// As [`Pipeline::run`], and the cycle, depth and missing-pipeline errors
    /// of the `pipeline` processor.
    pub fn run_in(
        &self,
        source: &[u8],
        geo: Option<&dyn GeoLookup>,
        pipelines: &dyn Pipelines,
        own: &str,
    ) -> Result<Vec<u8>, String> {
        let Ok(mut doc @ Json::Obj(_)) = parse(source) else {
            // ALLOC: error path; one message.
            return Err("the document source is not a JSON object".to_owned());
        };
        let cx = run::Cx {
            geo: geo.unwrap_or(&NoGeo),
            pipelines,
            // ALLOC: one entry a pipeline being run, at most the nesting bound.
            stack: std::cell::RefCell::new(vec![own.to_owned()]),
            dropped: std::cell::Cell::new(false),
        };
        self.apply(&mut doc, &cx)?;
        if cx.dropped.get() {
            // ALLOC: one short message, only for a dropped document.
            return Err(DROPPED.to_owned());
        }
        Ok(doc.to_json().into_bytes())
    }

    /// Runs the pipeline over a parsed document: the processors, then the
    /// pipeline's own `on_failure` if one failed.
    pub(in crate::ingest) fn apply(&self, doc: &mut Json, cx: &run::Cx<'_>) -> Result<(), String> {
        if let Err(reason) = run::run_all(&self.processors, doc, cx) {
            if self.on_failure.is_empty() {
                return Err(reason);
            }
            run::run_all(&self.on_failure, doc, cx)?;
        }
        Ok(())
    }
}
