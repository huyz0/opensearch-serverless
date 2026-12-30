//! `GET|HEAD /{index}/_doc/{id}` and `/{index}/_source/{id}` over the shards
//! this node writes: the realtime read of one document, answered as
//! `RestGetAction` and `RestGetSourceAction` do.

use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;
#[cfg(feature = "reader")]
use std::sync::OnceLock;

use oss_rest::filter_path::Filter;
use oss_rest::{
    Exception, JSON, Length, Meta, Method, Request, Response, RestError, RouteError, Router,
    write_json_str,
};
use oss_writer::bulk::{IndexInfo, Purpose};
use oss_writer::index::Fetched;

use crate::bulk_route::refresh;
use crate::writer::WriterRole;

#[cfg(feature = "reader")]
#[path = "security_mget.rs"]
pub(crate) mod security;

#[path = "get_published.rs"]
pub(crate) mod published;
#[path = "get_version.rs"]
mod version;
pub(crate) use version::VersionAsk;

/// What a get takes.
const DOC_PARAMS: &[&str] = &[
    "realtime",
    "refresh",
    "routing",
    "preference",
    "version",
    "version_type",
    "_source",
    "_source_includes",
    "_source_excludes",
];

/// What a source get takes.
const SOURCE_PARAMS: &[&str] = &[
    "realtime",
    "refresh",
    "routing",
    "preference",
    "version",
    "version_type",
    "_source",
    "_source_includes",
    "_source_excludes",
];

/// Which of the two APIs answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Api {
    /// The document, with its metadata and `_source`.
    Doc,
    /// Its `_source` alone.
    Source,
}

/// Serves the document get APIs over a [`WriterRole`].
pub struct GetService {
    role: Arc<WriterRole>,
    #[cfg(feature = "reader")]
    published: OnceLock<Arc<dyn published::PublishedGets>>,
    #[cfg(feature = "reader")]
    mget_authorizer: OnceLock<Arc<dyn MultiGetAuthorizer>>,
}

/// Checks the names a multi-get batch will read before any document fetch.
#[cfg(feature = "reader")]
pub(crate) trait MultiGetAuthorizer: Send + Sync {
    fn authorize(&self, req: &Request<'_>, names: &[&str]) -> Result<(), RestError>;
    fn unresolved(&self, req: &Request<'_>) -> RestError;
}

/// The reason for a name no index or alias carries. A pattern or `_all` is
/// never expanded here (that would list on every request), so it says so
/// and points to an alias instead of reading like a missing index.
fn missing_reason(index: &str) -> String {
    if index.contains(['*', '?']) || index == "_all" {
        // ALLOC: error path; one message.
        format!(
            "no such index [{index}]: wildcard and _all index expressions are not supported by this node, use an alias"
        )
    } else {
        // ALLOC: error path; one message.
        format!("no such index [{index}]")
    }
}

/// `IndexNotFoundException` for a name no route knows.
pub(crate) fn index_not_found(index: &str) -> RestError {
    RestError::exception(
        404,
        // ALLOC: error path; one message and the name, three times.
        Exception::new("index_not_found_exception", missing_reason(index))
            .with_meta("index", Meta::Str(index.to_owned()))
            .with_meta("resource.id", Meta::Str(index.to_owned()))
            .with_meta("resource.type", Meta::Str("index_or_alias".to_owned()))
            .with_meta("index_uuid", Meta::Str("_na_".to_owned())),
    )
}

/// The answer to a lookup that failed with `error`: 503 when the store
/// could not answer it, so it is retried, else 400.
pub(crate) fn lookup_failed(error: Exception) -> RestError {
    RestError::exception(oss_writer::bulk::lookup_status(&error), error)
}

/// A boolean parameter, `default` when it is absent.
fn flag(req: &Request<'_>, name: &str, default: bool) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(RestError::illegal_argument(format!(
            "Failed to parse value [{other}] as only [true] or [false] are allowed."
        ))),
    }
}

/// What a get answers of the source, as `FetchSourceContext.parseFromRestRequest`
/// reads it: `_source` is `true`, `false` or a list of includes, and
/// `_source_includes` and `_source_excludes` are lists.
pub(crate) struct SourceAsk {
    /// Whether the source is answered.
    pub(crate) fetch: bool,
    /// What filters it; nothing when it is answered whole.
    pub(crate) filter: Option<Filter>,
}

/// `name`'s comma-separated list, nothing when absent or empty.
fn list(req: &Request<'_>, name: &str) -> Vec<String> {
    req.param(name)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        // ALLOC: the names in one parameter, bounded by its length.
        .unwrap_or_default()
}

impl SourceAsk {
    /// The source whole, nothing of it (`fetch` false), or filtered.
    pub(crate) fn new(
        fetch: bool,
        includes: &[String],
        excludes: &[String],
    ) -> Result<Self, RestError> {
        // ALLOC: one reference a name.
        let inc: Vec<&str> = includes.iter().map(String::as_str).collect();
        // ALLOC: one reference a name.
        let exc: Vec<&str> = excludes.iter().map(String::as_str).collect();
        let filter = if fetch {
            Filter::new(&inc, &exc)?
        } else {
            None
        };
        Ok(Self { fetch, filter })
    }
}

/// The request's `_source`, `_source_includes` and `_source_excludes`: the
/// fetch flag, the includes and the excludes.
pub(crate) fn source_params(req: &Request<'_>) -> (bool, Vec<String>, Vec<String>) {
    let (fetch, mut includes) = match req.param("_source").as_deref() {
        None | Some("" | "true") => (true, Vec::new()),
        Some("false") => (false, Vec::new()),
        Some(_) => (true, list(req, "_source")),
    };
    includes.extend(list(req, "_source_includes"));
    (fetch, includes, list(req, "_source_excludes"))
}

/// The request's [`SourceAsk`].
fn source_ask(req: &Request<'_>) -> Result<SourceAsk, RestError> {
    let (fetch, includes, excludes) = source_params(req);
    SourceAsk::new(fetch, &includes, &excludes)
}

/// Writes `source`, filtered when `ask` says so.
pub(crate) fn write_source(
    out: &mut dyn Write,
    source: &[u8],
    ask: SourceAsk,
) -> std::io::Result<()> {
    match ask.filter {
        Some(filter) => filter.apply(source, out),
        None => out.write_all(source),
    }
}

/// The shard of `index` that holds `id`.
pub(crate) fn shard_of(
    index: &IndexInfo,
    id: &str,
    routing: Option<&str>,
) -> Result<u32, RestError> {
    let missing = || {
        RestError::exception(
            400,
            // ALLOC: error path; one message.
            Exception::new(
                "routing_missing_exception",
                format!("routing is required for [{}]/[{id}]", index.name),
            )
            // ALLOC: error path; two names.
            .with_meta("index", Meta::Str(index.name.clone()))
            .with_meta("index_uuid", Meta::Str(index.uuid.clone())),
        )
    };
    if routing.is_none() && index.routing_required {
        return Err(missing());
    }
    index
        .routing()
        .and_then(|r| r.shard_for(id, routing))
        .map_err(|_| missing())
}

/// Writes a get's answer for `id` of `index`: its metadata, and its source
/// as `source` asks, when it was found.
pub(crate) fn write_doc(
    out: &mut dyn Write,
    index: &str,
    id: &str,
    found: Option<&Fetched>,
    source: SourceAsk,
) -> std::io::Result<()> {
    out.write_all(b"{\"_index\":")?;
    write_json_str(&mut *out, index)?;
    out.write_all(b",\"_id\":")?;
    write_json_str(&mut *out, id)?;
    if let Some(doc) = found {
        write!(
            out,
            ",\"_version\":{},\"_seq_no\":{},\"_primary_term\":{}",
            doc.version, doc.seq_no, doc.primary_term
        )?;
        if let Some(routing) = &doc.routing {
            out.write_all(b",\"_routing\":")?;
            write_json_str(&mut *out, routing)?;
        }
        out.write_all(b",\"found\":true")?;
        if source.fetch {
            out.write_all(b",\"_source\":")?;
            write_source(out, &doc.source, source)?;
        }
    } else {
        out.write_all(b",\"found\":false")?;
    }
    out.write_all(b"}")
}

impl GetService {
    /// A service reading from `role`.
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self {
            role,
            #[cfg(feature = "reader")]
            published: OnceLock::new(),
            #[cfg(feature = "reader")]
            mget_authorizer: OnceLock::new(),
        }
    }

    #[cfg(feature = "reader")]
    pub(crate) fn set_mget_authorizer(&self, authorizer: Arc<dyn MultiGetAuthorizer>) -> bool {
        self.mget_authorizer.set(authorizer).is_ok()
    }

    #[cfg(feature = "reader")]
    pub(crate) fn authorize_mget(
        &self,
        req: &Request<'_>,
        names: &[&str],
    ) -> Result<(), RestError> {
        match self.mget_authorizer.get() {
            Some(authorizer) => authorizer.authorize(req, names),
            None if req.identity().is_none() => Ok(()),
            None => Err(RestError::exception(
                403,
                Exception::new(
                    "security_exception",
                    "multi get has no configured body authorizer",
                ),
            )),
        }
    }

    #[cfg(feature = "reader")]
    pub(crate) fn authorize_mget_resolution_error(
        &self,
        req: &Request<'_>,
    ) -> Result<(), RestError> {
        match self.mget_authorizer.get() {
            Some(authorizer) => Err(authorizer.unresolved(req)),
            None if req.identity().is_none() => Ok(()),
            None => Err(RestError::exception(
                403,
                Exception::new(
                    "security_exception",
                    "multi get has no configured body authorizer",
                ),
            )),
        }
    }

    /// The index `name` stands for and the live document `id` in it, from
    /// the shard's owner; refreshed first when asked.
    pub(crate) fn fetch(
        &self,
        name: &str,
        id: &str,
        routing: Option<&str>,
        realtime: bool,
        refresh: bool,
    ) -> Result<(IndexInfo, Option<Fetched>), RestError> {
        let index = self.resolve(name)?;
        // ALLOC: none; an empty set.
        let mut once = HashSet::new();
        self.fetch_refreshing(index, id, routing, realtime, refresh.then_some(&mut once))
    }

    /// The index a get naming `name` reads: the index, or the only index
    /// of an alias.
    ///
    /// # Errors
    ///
    /// 404 for no index or alias; 400 for an alias of several indexes; 503
    /// when the store could not answer the lookup.
    pub(crate) fn resolve(&self, name: &str) -> Result<IndexInfo, RestError> {
        match self.role.resolve_index(name, Purpose::Read) {
            Ok(Some(index)) if index.read_block => Err(RestError::exception(
                403,
                // ALLOC: error path; one message.
                Exception::new(
                    "cluster_block_exception",
                    format!("index [{name}] blocked by: [FORBIDDEN/7/index read (api)];"),
                ),
            )),
            Ok(Some(index)) => Ok(index),
            Ok(None) => Err(index_not_found(name)),
            Err(e) => Err(lookup_failed(e)),
        }
    }

    /// [`Self::fetch`], refreshing the shard first only when `refreshed` is
    /// given and does not hold it yet, so a request of many gets refreshes
    /// each shard once.
    pub(crate) fn fetch_refreshing(
        &self,
        index: IndexInfo,
        id: &str,
        routing: Option<&str>,
        realtime: bool,
        refreshed: Option<&mut HashSet<(String, u32)>>,
    ) -> Result<(IndexInfo, Option<Fetched>), RestError> {
        let shard = shard_of(&index, id, routing)?;
        if let Some(found) = self.follower_get(&index, id, routing)? {
            return Ok((index, found));
        }
        // ALLOC: one entry a shard refreshed, bounded by the gets of the request.
        if let Some(seen) = refreshed
            && seen.insert((index.name.clone(), shard))
        {
            self.role
                .refresh_owned(&index, shard)
                .map_err(|e| RestError::simple(500, e))?;
        }
        let found = self
            .role
            .get_owned(&index, shard, id, realtime)
            .map_err(|reason| {
                RestError::exception(
                    503,
                    Exception::new("no_shard_available_action_exception", reason),
                )
            })?;
        Ok((index, found))
    }

    fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        api: Api,
    ) -> Result<(), RestError> {
        let name = req.path_param("index").unwrap_or_default();
        let id = req.path_param("id").unwrap_or_default();
        let realtime = flag(req, "realtime", true)?;
        let refresh = refresh(req.param("refresh").as_deref())?;
        let source = source_ask(req)?;
        let versioned = version::VersionAsk::parse(req)?;
        let routing = req.param("routing");
        let (index, found) = self.fetch(&name, &id, routing.as_deref(), realtime, refresh)?;
        versioned.check(&index, &id, routing.as_deref(), found.as_ref())?;
        match (api, found) {
            (Api::Doc, found) => {
                let status = if found.is_some() { 200 } else { 404 };
                let mut out = resp.start(status, Some(JSON), Length::Chunked, &[])?;
                write_doc(&mut out, &index.name, &id, found.as_ref(), source)?;
                out.flush()?;
                out.finish()
            }
            (Api::Source, Some(doc)) => {
                let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
                write_source(&mut out, &doc.source, source)?;
                out.flush()?;
                out.finish()
            }
            (Api::Source, None) => Err(RestError::exception(
                404,
                // ALLOC: error path; one message.
                Exception::new(
                    "resource_not_found_exception",
                    format!("Source not found [{}]/[{id}]", index.name),
                ),
            )),
        }
    }
}

/// A `terms` lookup's document read as a realtime get: from the shard's
/// owner, unrefreshed, as `TermsQueryBuilder.fetch` reads it.
#[cfg(feature = "reader")]
impl crate::search::DocSource for GetService {
    fn source(
        &self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Vec<u8>>, RestError> {
        let (_, found) = self.fetch(index, id, routing, true, false)?;
        Ok(found.map(|doc| doc.source))
    }

    fn document(
        &self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<(Vec<u8>, i64)>, RestError> {
        let (_, found) = self.fetch(index, id, routing, true, false)?;
        Ok(found.map(|doc| (doc.source, doc.version)))
    }
}

/// The routes of the document get APIs: `GET` and `HEAD` of each.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<GetService>) -> Result<Router, RouteError> {
    let mut router = router;
    let table: [(&str, Api, &[&str]); 2] = [
        ("/{index}/_doc/{id}", Api::Doc, DOC_PARAMS),
        ("/{index}/_source/{id}", Api::Source, SOURCE_PARAMS),
    ];
    for (path, api, params) in table {
        for method in [Method::Get, Method::Head] {
            let service = Arc::clone(&service);
            router = router.route(
                method,
                path,
                params,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    service.handle(req, resp, api)
                },
            )?;
        }
    }
    #[cfg(feature = "reader")]
    let router = crate::mget_route::routes(router, &service)?;
    Ok(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/ebs-own-reopen AC-7
    #[test]
    fn a_lookup_the_store_did_not_answer_is_503_any_other_failure_400() {
        let down = lookup_failed(oss_writer::bulk::lookup_unavailable("a", "down"));
        assert_eq!(down.status(), 503);
        let other = lookup_failed(Exception::new("illegal_argument_exception", "two"));
        assert_eq!(other.status(), 400);
    }
}
