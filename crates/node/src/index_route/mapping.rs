//! The mapping routes of index admin: read an index's mapping back and add
//! fields to it.
//!
//! Ported from `MappingUpdateHandler` and the `_mapping` routes of
//! `IndexAdminHandler` (shell 429b4cbc): one concrete index, over the
//! descriptor register, with `oss-coordinator`'s plan for the merge.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_coordinator::indices::admin::check_name;
use oss_coordinator::indices::mapping_update::{ATTEMPTS, MappingPlan, plan_limited};
use oss_mem::{MemoryBudget, Pool};
use oss_meta::{MetaError, Target};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use oss_ext::pin::{Pin, ResolvedLimits};
use oss_rest::Exception;
use oss_writer::mapping::{Limits, Mapping, ParseOptions};

use super::{IndexService, refusal};
use crate::route_util::{read_body, refuse};

/// The most bytes of a mapping update body.
const MAX_BODY_BYTES: usize = 1 << 20;

/// The query parameters a mapping read accepts and has nothing to do for:
/// one node, no replicas, no closed or hidden indices, nothing to wait for.
const GET_PARAMS: &[&str] = &[
    "local",
    "include_defaults",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "master_timeout",
    "cluster_manager_timeout",
    "timeout",
    "wait_for_active_shards",
    "include_type_name",
    "flat_settings",
];

/// The same for an update.
const PUT_PARAMS: &[&str] = &[
    "write_index_only",
    "timeout",
    "master_timeout",
    "cluster_manager_timeout",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "include_type_name",
];

/// The acknowledgement of an update.
const ACKNOWLEDGED: &[u8] = br#"{"acknowledged":true}"#;

fn knn_from_descriptor(settings: &[u8], budget: &MemoryBudget) -> Result<bool, RestError> {
    if settings.is_empty() {
        return Ok(true);
    }
    let _permit = budget
        .try_reserve(Pool::RequestBodies, settings.len().saturating_mul(64))
        .map_err(|error| RestError::circuit_breaking(&error, "index settings"))?;
    // ALLOC: parsing this descriptor's bounded settings under the request permit.
    Ok(crate::writer::stored_codec::of(settings).index_knn)
}

pub(super) fn not_found(index: &str) -> RestError {
    crate::get_route::index_not_found(index)
}

impl IndexService {
    /// What `name`'s register holds, with a name no index may have (a list,
    /// a wildcard) as an absent one: not an index, not a failure.
    pub(super) fn held<'b>(
        &self,
        name: &str,
        buf: &'b mut [u8],
    ) -> Result<(u64, Target<'b>), RestError> {
        match self.descriptors.resolve(name, buf) {
            Ok(held) => Ok((held.generation, held.target)),
            Err(MetaError::InvalidName(_)) => Ok((0, Target::Absent)),
            Err(e) => Err(refuse(500, "index_lookup_failure", e.to_string())),
        }
    }

    /// `GET /{index}/_mapping` and `/_mappings`: the stored mapping of one
    /// concrete index, as the Java renders its descriptor's mapping.
    pub fn mapping(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .ok_or_else(|| RestError::illegal_argument("an index is required"))?;
        check_name(&index, false).map_err(refusal)?;
        super::get::read_options(req)?;
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one buffer a request, buffer_bytes, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let (_, target) = self.held(&index, &mut buf)?;
        let Target::Index(record) = target else {
            return Err(not_found(&index));
        };
        let mapping = record.mapping.as_deref().unwrap_or("{}");
        // ALLOC: the answer, the name and the stored mapping, bounded by the descriptor buffer.
        let mut body: Vec<u8> = Vec::with_capacity(mapping.len().saturating_add(64));
        body.push(b'{');
        oss_rest::write_json_str(&mut body, &record.name)
            .map_err(|e| refuse(500, "index_lookup_failure", e.to_string()))?;
        body.extend_from_slice(b":{\"mappings\":");
        body.extend_from_slice(mapping.as_bytes());
        body.extend_from_slice(b"}}");
        resp.send(200, JSON, &body)
    }

    /// `PUT|POST /{index}/_mapping` and `/_mappings`: adds the body's fields
    /// to the stored mapping of one concrete index.
    pub fn put_mapping(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .ok_or_else(|| RestError::illegal_argument("an index is required"))?;
        check_name(&index, false).map_err(refusal)?;
        let body = read_body(req, MAX_BODY_BYTES, "the mapping body is too large")?;
        req.body().reserve(self.buffer_bytes)?;
        self.update_mapping(&index, &body, &req.body().budget(), &|_| {})?;
        resp.send(200, JSON, ACKNOWLEDGED)
    }

    /// Plans and swaps the merge of `body` into `index`'s mapping, again
    /// when the swap is lost; `between` runs after each read and before its
    /// swap, with the attempt's number.
    pub(super) fn update_mapping(
        &self,
        index: &str,
        body: &[u8],
        budget: &MemoryBudget,
        between: &dyn Fn(u32),
    ) -> Result<(), RestError> {
        if body.is_empty() {
            return Err(refuse(400, "missing_body", "a mapping body is required"));
        }
        for attempt in 0..ATTEMPTS {
            // ALLOC: one buffer an attempt, buffer_bytes, as a read's.
            let mut buf = vec![0u8; self.buffer_bytes];
            let (generation, target) = self.held(index, &mut buf)?;
            let Target::Index(record) = target else {
                return Err(not_found(index));
            };
            let index_knn = self
                .knn_on()
                .then(|| knn_from_descriptor(record.settings, budget))
                .transpose()?;
            let options = ParseOptions {
                knn: index_knn,
                knn_models: self.knn_on() && self.model_refs.is_some(),
                faiss_hnsw: self.knn_faiss_hnsw.load(Ordering::Relaxed),
                geo: self.geo,
                wildcard: self.wildcard_on(),
                percolator: cfg!(feature = "reader"),
                custom_analyzers: true,
                ..ParseOptions::default()
            };
            let mut comparison = None;
            let mut comparison_error = None;
            let planned = plan_limited(
                record.mapping.as_deref(),
                Some(body),
                options,
                Limits::of_settings(record.settings),
                &mut |bytes| {
                    // Each comparison has released its arrays before the next call.
                    drop(comparison.take());
                    match budget.try_reserve(Pool::RequestBodies, bytes) {
                        Ok(permit) => {
                            comparison = Some(permit);
                            Ok(())
                        }
                        Err(error) => {
                            comparison_error = Some(RestError::circuit_breaking(
                                &error,
                                "legacy template comparison",
                            ));
                            Err(oss_writer::mapping::MappingError::of_kind(
                                "circuit_breaking_exception",
                                "legacy template comparison was not admitted",
                            ))
                        }
                    }
                },
            );
            // The comparator's arrays have been freed before the plan returns.
            drop(comparison);
            if let Some(error) = comparison_error {
                return Err(error);
            }
            let merged = match planned.map_err(refusal)? {
                MappingPlan::Unchanged => return Ok(()),
                MappingPlan::Replace(text) => text,
            };
            between(attempt);
            // The models the merged mapping names are recorded before the
            // descriptor that names them is written, as a create does.
            let parsed = Mapping::from_descriptor(Some(&merged))
                .map_err(|e| RestError::exception(400, mapping_failure(&e)))?;
            // A field names only an analyzer the index defines.
            let defined: Vec<String> = oss_doc::lucene::custom::from_descriptor(record.settings)
                .map_err(|e| refuse(400, "illegal_argument_exception", e.message().to_owned()))?
                .map(|r| {
                    r.names()
                        .map(str::to_owned)
                        .chain(r.normalizer_names().map(|n| {
                            // ALLOC: one name a normalizer, at most MAX_ANALYZERS.
                            format!("{}{n}", oss_doc::mapping::analyzers::NORMALIZER_PREFIX)
                        }))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(name) = parsed
                .custom_analyzer_names()
                .into_iter()
                .find(|n| !defined.contains(n))
            {
                return Err(refuse(
                    400,
                    "mapper_parsing_exception",
                    super::analysis::not_configured(&name),
                ));
            }
            if parsed.context_aware_grouping().is_some()
                && !crate::writer::opener::context_aware_enabled(record.settings)
            {
                return Err(refuse(
                    400,
                    "illegal_argument_exception",
                    "[context_aware_grouping] requires the setting [index.context_aware.enabled] to be true",
                ));
            }
            if let Some(source) = parsed.context_aware_grouping_script() {
                crate::writer::opener::grouping_script::check(source).map_err(|m| {
                    refuse(
                        400,
                        "mapper_parsing_exception",
                        format!("[context_aware_grouping] script does not compile: {m}"),
                    )
                })?;
            }
            let models = parsed.model_ids();
            self.name_models(index, &models)?;
            let at = oss_meta::HeldAt::of(&record, generation);
            let mut updated = record.clone();
            let slack = 8 << 10;
            updated.mapping = Some(Cow::Owned(merged));
            updated.mapping_version = updated.mapping_version.saturating_add(1);
            let size = updated
                .mapping
                .as_deref()
                .map_or(0, str::len)
                .saturating_mul(2)
                .saturating_add(self.buffer_bytes)
                .saturating_add(slack);
            // ALLOC: the record written, bounded by the mapping and the descriptor buffer.
            let mut out = vec![0u8; size];
            let swapped = self
                .descriptors
                .update(at, &updated, &mut out)
                .map_err(|e| crate::route_util::meta_failed(&e, 500, "index_update_failure"))?;
            if swapped.is_some() {
                return Ok(());
            }
        }
        Err(refuse(
            409,
            "status_exception",
            // ALLOC: error path; one message.
            format!("the mapping for {index} is being changed concurrently; retry"),
        ))
    }
}

/// Registers the mapping routes on `router`.
pub(super) fn routes(router: Router, service: &Arc<IndexService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/{index}/_mapping", "/{index}/_mappings"] {
        let read = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            GET_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| read.mapping(req, resp),
        )?;
        for method in [Method::Put, Method::Post] {
            let write = Arc::clone(service);
            router = router.route(
                method,
                path,
                PUT_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| write.put_mapping(req, resp),
            )?;
        }
    }
    super::mapping_field::routes(router, service)
}

impl IndexService {
    /// Parses the mapping of a create as the node indexes, and returns it as
    /// `MapperService` keeps it, parameters in its order. `index_knn` is the
    /// create's `index.knn`, if it gives one. A `context_aware_grouping` is
    /// refused unless the create sets `index.context_aware.enabled`.
    pub(super) fn create_mapping(
        &self,
        text: &str,
        pins: &[(Pin, ResolvedLimits)],
        index_knn: Option<bool>,
        read: &[(String, String)],
        defined: &[String],
    ) -> Result<(String, Vec<String>), RestError> {
        let limits = crate::create_settings::limits_of(read);
        let context_aware = crate::create_settings::context_aware_of(read);
        // An index that does not set `index.knn` takes it as true where the
        // node accepts the type, so a create that omits it keeps working.
        let options = ParseOptions {
            knn: self.knn_on().then_some(index_knn.unwrap_or(true)),
            // A model field is accepted only where its references are kept.
            knn_models: self.knn_on() && self.model_refs.is_some(),
            faiss_hnsw: self.knn_faiss_hnsw.load(Ordering::Relaxed),
            nested: self.nested_on(),
            geo: self.geo,
            percolator: cfg!(feature = "reader"),
            wildcard: self.wildcard_on(),
            custom_analyzers: true,
        };
        let parsed = Mapping::parse_limited(text.as_bytes(), options, !pins.is_empty(), limits)
            .map_err(|e| {
                if e.is_unsupported() {
                    return refuse(400, "mapper_parsing_exception", e.reason);
                }
                // A mapping the parse refused is already `Failed to parse mapping [_doc]`.
                RestError::exception(400, mapping_failure(&e))
            })?;
        if let Some(name) = parsed
            .ext_analyzer_names()
            .into_iter()
            .find(|n| !pins.iter().any(|(p, _)| &p.name == n))
        {
            return Err(refuse(
                400,
                "mapper_parsing_exception",
                // ALLOC: error path; one message.
                format!("analyzer [{name}] has not been configured in mappings"),
            ));
        }
        if let Some(name) = parsed
            .custom_analyzer_names()
            .into_iter()
            .find(|n| !defined.contains(n))
        {
            return Err(refuse(
                400,
                "mapper_parsing_exception",
                super::analysis::not_configured(&name),
            ));
        }
        if parsed.context_aware_grouping().is_some() && !context_aware {
            return Err(refuse(
                400,
                "mapper_parsing_exception",
                "[context_aware_grouping] requires the setting [index.context_aware.enabled] to be true",
            ));
        }
        if let Some(source) = parsed.context_aware_grouping_script() {
            crate::writer::opener::grouping_script::check(source).map_err(|m| {
                refuse(
                    400,
                    "mapper_parsing_exception",
                    format!("[context_aware_grouping] script does not compile: {m}"),
                )
            })?;
        }
        Ok((parsed.to_json(), parsed.model_ids()))
    }
}

/// A mapping refusal as its exception chain.
fn mapping_failure(e: &oss_doc::mapping::MappingError) -> Exception {
    // ALLOC: error path; the refusal's message.
    let mut out = if e.ty == oss_doc::mapping::JAVA_PARSE {
        Exception::new("parse_exception", e.reason.clone()).plain()
    } else if e.ty == "validation_exception" {
        // `ValidationException` is the plugin's own, not an `OpenSearchException`.
        Exception::new(e.ty, e.reason.clone()).plain()
    } else {
        Exception::new(e.ty, e.reason.clone())
    };
    if let Some(cause) = &e.caused_by {
        out = out.caused_by(mapping_failure(cause));
    }
    out
}

#[cfg(test)]
#[path = "mapping_tests.rs"]
mod tests;
