//! `_ingest/pipeline`: store, read and remove ingest pipelines over the
//! document set.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/PipelineHandler.java`
//! (its put, get and delete routes), over `oss-meta`'s [`DocSet`] and
//! `oss-coordinator`'s `pipeline_admin`; and `_simulate`, which runs a stored
//! or an inline pipeline over sample documents and stores nothing.

use std::io::Write;
use std::sync::{Arc, OnceLock};

use oss_blob::BlobStore;
use oss_coordinator::ingest::{Pipeline, Pipelines};
use oss_coordinator::pipeline_admin::{concrete_id, render, select, validate};
use oss_coordinator::pipeline_simulate::{self, read};
use oss_format::{DocKind, MAX_DOC_BYTES};
use oss_meta::{DocSet, DocSetCache, MetaError};
use oss_rest::{
    JSON, Length, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};

use crate::route_util::{read_body, refuse, refused};

/// The query parameters a pipeline request accepts and has nothing to do for.
const PARAMS: &[&str] = &["master_timeout", "cluster_manager_timeout", "timeout"];

/// The query parameters a simulation accepts: `verbose` is read and refused.
const SIMULATE_PARAMS: &[&str] = &["verbose"];

const ACKNOWLEDGED: &str = "{\"acknowledged\":true}";

/// Serves the pipeline routes over the ingest pipeline set.
pub struct PipelineService {
    docs: DocSet,
    cache: DocSetCache,
    buffer_bytes: usize,
}

impl PipelineService {
    /// A service over the set under `base` in `store`; each request holds up
    /// to two buffers of `buffer_bytes`, charged to the request-body pool.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that is not empty and does not end in `/`.
    pub fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        buffer_bytes: usize,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            docs: DocSet::new(Arc::clone(store), base, DocKind::IngestPipeline)?,
            cache: DocSetCache::new(),
            buffer_bytes,
        })
    }

    /// `_simulate`: the pipeline of the path's id, or the body's own, over the
    /// body's documents.
    fn simulate(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if req.param("verbose").is_some_and(|v| v != "false") {
            return Err(refuse(
                501,
                "not_implemented",
                "verbose simulation is not supported",
            ));
        }
        let id = req.path_param("id").map(|n| n.into_owned());
        let body = read_body(req, MAX_DOC_BYTES, "a simulation is larger than 1 MiB")?;
        if body.is_empty() {
            return Err(refuse(400, "missing_body", "a simulation body is required"));
        }
        let simulation = read(&body, id.is_some()).map_err(refused)?;
        match (&id, &simulation.pipeline) {
            (_, Some(definition)) => {
                let pipeline = Pipeline::compile(definition)
                    .map_err(|e| refuse(400, "invalid_pipeline", e))?;
                let answer = pipeline_simulate::render(&pipeline, &simulation.docs);
                resp.send(200, JSON, answer.as_bytes())
            }
            (Some(id), None) => {
                req.body().reserve(self.buffer_bytes.saturating_mul(2))?;
                // ALLOC: two scratch buffers a request, buffer_bytes each, reserved above.
                let mut marker = vec![0u8; self.buffer_bytes];
                let mut doc = vec![0u8; self.buffer_bytes];
                let snapshot = self
                    .docs
                    .snapshot(&self.cache, &mut marker, &mut doc)
                    .map_err(|e| failed(&e))?;
                let stored = crate::ingest_run::SnapshotPipelines::new(snapshot);
                let Some(found) = stored.get(id) else {
                    // ALLOC: error path; one message.
                    return Err(refuse(
                        404,
                        "resource_not_found_exception",
                        format!("pipeline [{id}] is missing"),
                    ));
                };
                let pipeline = found.map_err(|e| refuse(500, "pipeline_failure", e))?;
                let answer = pipeline_simulate::render_in(&pipeline, &simulation.docs, &stored, id);
                resp.send(200, JSON, answer.as_bytes())
            }
            (None, None) => Err(refuse(400, "illegal_argument_exception", "no pipeline")),
        }
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let id = req.path_param("id").map(|n| n.into_owned());
        match req.method() {
            Method::Put | Method::Post => {
                let id = id.ok_or_else(|| RestError::illegal_argument("an id is required"))?;
                concrete_id(&id).map_err(refused)?;
                let body = read_body(req, MAX_DOC_BYTES, "a pipeline is larger than 1 MiB")?;
                if body.is_empty() {
                    return Err(refuse(400, "missing_body", "a pipeline body is required"));
                }
                validate(&body).map_err(refused)?;
                req.body().reserve(self.buffer_bytes)?;
                // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
                let mut marker = vec![0u8; self.buffer_bytes];
                self.docs
                    .put(&id, &body, false, &mut marker)
                    .map_err(|e| failed(&e))?;
                resp.send(200, JSON, ACKNOWLEDGED.as_bytes())
            }
            Method::Delete => {
                let id = id.ok_or_else(|| RestError::illegal_argument("an id is required"))?;
                concrete_id(&id).map_err(refused)?;
                req.body().reserve(self.buffer_bytes)?;
                // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
                let mut marker = vec![0u8; self.buffer_bytes];
                if self.docs.delete(&id, &mut marker).map_err(|e| failed(&e))? {
                    resp.send(200, JSON, ACKNOWLEDGED.as_bytes())
                } else {
                    // ALLOC: error path; one message.
                    Err(refuse(
                        404,
                        "pipeline_missing",
                        format!("no such pipeline: {id}"),
                    ))
                }
            }
            _ => {
                req.body().reserve(self.buffer_bytes.saturating_mul(2))?;
                // ALLOC: two scratch buffers a request, buffer_bytes each, reserved above.
                let mut marker = vec![0u8; self.buffer_bytes];
                let mut doc = vec![0u8; self.buffer_bytes];
                let snapshot = self
                    .docs
                    .snapshot(&self.cache, &mut marker, &mut doc)
                    .map_err(|e| failed(&e))?;
                let found = select(snapshot.docs(), id.as_deref()).map_err(refused)?;
                resp.send(200, JSON, render(&found).as_bytes())
            }
        }
    }
}

/// GrokProcessorGetAction returns the built-in bank, never pipeline overrides.
fn grok(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let sorted = match req.param("s").as_deref() {
        None | Some("false") => false,
        Some("" | "true") => true,
        Some(v) if v.trim().is_empty() => false,
        Some(v) => {
            // ALLOC: error path, one bounded URL value.
            return Err(RestError::illegal_argument(format!(
                "Failed to parse value [{v}] as only [true] or [false] are allowed."
            )));
        }
    };
    let bank = oss_coordinator::ingest::grok_patterns();
    let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
    out.write_all(b"{\"patterns\":{")?;
    let mut first = true;
    let mut entry = |(name, pattern): (&str, &str)| -> std::io::Result<()> {
        if !first {
            out.write_all(b",")?;
        }
        first = false;
        write_json_str(&mut out, name)?;
        out.write_all(b":")?;
        write_json_str(&mut out, pattern)
    };
    if sorted {
        static SORTED: OnceLock<Vec<(&str, &str)>> = OnceLock::new();
        let pairs = SORTED.get_or_init(|| {
            // ALLOC: once per process, one pair of references per built-in pattern.
            let mut pairs: Vec<_> = bank.iter().map(|(&k, &v)| (k, v)).collect();
            pairs.sort_unstable_by_key(|&(k, _)| k);
            pairs
        });
        for &pair in pairs {
            entry(pair)?;
        }
    } else {
        for (&name, &pattern) in bank {
            entry((name, pattern))?;
        }
    }
    out.write_all(b"}}")?;
    out.finish()
}

/// What a failed store call answers.
fn failed(e: &MetaError) -> RestError {
    match e {
        MetaError::TooManyDocs => refuse(400, "too_many_pipelines", e.to_string()),
        MetaError::InvalidDocName(_) | MetaError::InvalidArgument(_) => {
            refuse(400, "illegal_argument_exception", e.to_string())
        }
        // ALLOC: error path; one message.
        other => refuse(500, "pipeline_failure", other.to_string()),
    }
}

/// The pipeline routes: `PUT`, `POST`, `GET` and `DELETE` of one id, and a
/// `GET` of all.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: &Arc<PipelineService>) -> Result<Router, RouteError> {
    let mut router = router.route(Method::Get, "/_ingest/processor/grok", &["s"], grok)?;
    for method in [Method::Put, Method::Post, Method::Get, Method::Delete] {
        let service = Arc::clone(service);
        router = router.route(
            method,
            "/_ingest/pipeline/{id}",
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
        )?;
    }
    for method in [Method::Post, Method::Get] {
        for path in [
            "/_ingest/pipeline/_simulate",
            "/_ingest/pipeline/{id}/_simulate",
        ] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                path,
                SIMULATE_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| service.simulate(req, resp),
            )?;
        }
    }
    let service = Arc::clone(service);
    router.route(
        Method::Get,
        "/_ingest/pipeline",
        PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
    )
}
