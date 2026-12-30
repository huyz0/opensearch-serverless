//! Points in time over REST: freeze an index, release views, list them.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/PointInTimeHandler.java`
//! (its routes, refusals and answer shapes), over `oss-meta`'s
//! [`PointInTimeStore::capture`].

mod params;
mod remote;
#[cfg(all(test, feature = "reader"))]
mod remote_tests;

use std::io::Write;
use std::sync::Arc;

use oss_format::{looks_like_an_id, split_view_tag, tag_view};
use oss_meta::{CaptureError, DescriptorStore, MetaError, PitClock, PointInTimeStore};
use oss_rest::{
    Continued, Exception, JSON, Length, Method, Request, Response, RestError, RouteError, Router,
    write_json_str,
};

use crate::time_value::{DEFAULT_KEEP_ALIVE_MILLIS, MAX_KEEP_ALIVE_MILLIS, time_millis};
use params::{MAX_IDS, ids_of};

/// The query parameters a create takes; the unsupported ones are refused.
const CREATE_PARAMS: &[&str] = &[
    "keep_alive",
    "allow_partial_pit_creation",
    "routing",
    "preference",
    "ignore_unavailable",
    "expand_wildcards",
    "allow_no_indices",
];

fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

fn unsupported(reason: impl Into<String>) -> RestError {
    refuse(501, "unsupported_point_in_time", reason)
}

fn failed(e: &MetaError) -> RestError {
    // ALLOC: error path; the failure's words.
    refuse(500, "point_in_time_failure", e.to_string())
}

/// Whether each of `ids` names a view this cluster holds, asked for every id
/// before any is released.
#[cfg(feature = "reader")]
fn placed_here(req: &Request<'_>, ids: &[String]) -> Result<Vec<bool>, RestError> {
    Ok(placed(req, ids)?
        .into_iter()
        .map(|at| at == Continued::Here)
        .collect())
}

/// Where each of `ids` is served, asked for every id before any is
/// released.
fn placed(req: &Request<'_>, ids: &[String]) -> Result<Vec<Continued>, RestError> {
    ids.iter()
        // ALLOC: one placement an id, at most MAX_IDS or the views live here.
        .map(|id| req.continued(split_view_tag(id).1))
        .collect()
}

/// What each id another cluster holds came to there, and whether every
/// such cluster answered: each is asked once, for all of its ids.
fn released_elsewhere(
    req: &mut Request<'_>,
    ids: &[String],
    at: &[Continued],
) -> Result<(Vec<Option<bool>>, bool), RestError> {
    // ALLOC: one group a cluster, its ids at most MAX_IDS in all.
    let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
    for (id, at) in ids.iter().zip(at) {
        let Some(tag) = split_view_tag(id).1.filter(|_| *at == Continued::Elsewhere) else {
            continue;
        };
        match groups.iter_mut().find(|(seen, _)| *seen == tag) {
            Some((_, named)) => named.push(id.clone()),
            None => groups.push((tag, vec![id.clone()])),
        }
    }
    // ALLOC: one answer an id another cluster holds.
    let mut came: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut every = true;
    for (tag, named) in groups {
        let (released, answered) = remote::released_there(req, tag, &named)?;
        every &= answered;
        came.extend(named.into_iter().zip(released));
    }
    let answers = ids
        .iter()
        .zip(at)
        .map(|(id, at)| {
            (*at == Continued::Elsewhere).then(|| came.get(id).copied().unwrap_or(false))
        })
        .collect();
    Ok((answers, every))
}

/// Serves the point-in-time routes over the stores.
pub struct PitService {
    pits: PointInTimeStore,
    descriptors: DescriptorStore,
    clock: PitClock,
    buffer_bytes: usize,
    on_release: std::sync::OnceLock<ReleaseHook>,
}

/// What is told the id of each view a release removed.
pub type ReleaseHook = Arc<dyn Fn(&str) + Send + Sync>;

impl PitService {
    /// A service over `pits` and `descriptors`, telling the time by `clock`
    /// (the one `pits` uses). Each request holds one buffer of
    /// `buffer_bytes`, charged to the request-body pool; a view that does not
    /// fit it is refused.
    pub fn new(
        pits: PointInTimeStore,
        descriptors: DescriptorStore,
        clock: PitClock,
        buffer_bytes: usize,
    ) -> Self {
        Self {
            pits,
            descriptors,
            clock,
            buffer_bytes,
            on_release: std::sync::OnceLock::new(),
        }
    }

    /// Tells `hook` the id of every view a release removes, for what holds
    /// the view open on this node to close it. False when one is set already.
    pub fn set_release_hook(&self, hook: ReleaseHook) -> bool {
        self.on_release.set(hook).is_ok()
    }

    fn buffer(&self, req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one buffer a request, buffer_bytes, reserved above.
        Ok(vec![0u8; self.buffer_bytes])
    }

    /// `POST /{index}/_search/point_in_time`.
    pub fn create(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .ok_or_else(|| RestError::illegal_argument("an index is required"))?;
        let keep_alive = match req.param("keep_alive") {
            Some(v) => time_millis("keep_alive", &v)?,
            None => DEFAULT_KEEP_ALIVE_MILLIS,
        };
        if req.param("routing").is_some_and(|v| !v.is_empty())
            || req
                .param("preference")
                .is_some_and(|v| v.starts_with("_shards:"))
        {
            return Err(unsupported(
                "routing a PIT to a subset of shards is not supported",
            ));
        }
        if keep_alive > MAX_KEEP_ALIVE_MILLIS {
            return Err(refuse(
                400,
                "keep_alive_too_long",
                "keep_alive may be at most 1h; a view pins a commit's files for as long as it lives",
            ));
        }
        if index.contains([',', '*', '?']) {
            // ALLOC: error path; the name.
            return Err(unsupported(format!(
                "a point in time here is taken over one index, and [{index}] names several; take one per index"
            )));
        }
        let mut buf = self.buffer(req)?;
        let now = (self.clock)();
        let view = match self
            .pits
            .capture(&self.descriptors, &index, keep_alive, &mut buf)
        {
            // An alias of one index is that index: the view is taken over it.
            Err(CaptureError::IsAlias) => match self.sole_member(&index, &mut buf) {
                Some(member) => self
                    .pits
                    .capture(&self.descriptors, &member, keep_alive, &mut buf)
                    .map_err(|e| capture_refusal(&member, e))?,
                None => return Err(capture_refusal(&index, CaptureError::IsAlias)),
            },
            Err(e) => return Err(capture_refusal(&index, e)),
            Ok(view) => view,
        };
        let shards = view.shards.len();
        let id = tag_view(&view.id, req.continuation_tag().as_deref());
        let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        out.write_all(b"{\"pit_id\":")?;
        write_json_str(&mut out, &id)?;
        write!(
            out,
            ",\"_shards\":{{\"total\":{shards},\"successful\":{shards},\"skipped\":0,\"failed\":0}},\"creation_time\":{now},\"index\":"
        )?;
        write_json_str(&mut out, &view.index)?;
        write!(out, ",\"keep_alive_millis\":{keep_alive}}}")?;
        out.flush()?;
        out.finish()
    }

    /// The one index `alias` stands for, when it stands for exactly one and
    /// is not a data stream (one read, made only for an alias).
    fn sole_member(&self, alias: &str, buf: &mut [u8]) -> Option<String> {
        match self.descriptors.resolve(alias, buf).ok()?.target {
            oss_meta::Target::Alias(record) if !record.data_stream && record.indices.len() == 1 => {
                // ALLOC: one index name, only for an alias.
                record.indices.first().map(|name| name.to_string())
            }
            _ => None,
        }
    }

    /// `DELETE /_search/point_in_time` with a body, and `/{id}`.
    /// Ids that all name one other serverless cluster's views are sent to
    /// it, its answer relayed; a list naming several clusters releases each
    /// cluster's ids there, one question a cluster.
    pub fn delete(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let (ids, in_body) = match req.path_param("id") {
            Some(id) => (vec![id.into_owned()], false),
            None => (ids_of(req.body())?, true),
        };
        if let Some(tag) = crate::route_util::continuation::one_elsewhere(req, &ids)? {
            let body = if in_body {
                params::ids_body(req.body(), &ids)?
            } else {
                // A body beside a path id is read and dropped: the id is
                // sent alone.
                while req.body().next_chunk()?.is_some() {}
                Vec::new()
            };
            return req.send_on(resp, &tag, body);
        }
        self.release(req, resp, ids)
    }

    /// `DELETE /_search/point_in_time/_all`.
    pub fn delete_all(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.release(req, resp, vec!["_all".to_owned()])
    }

    fn release(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        ids: Vec<String>,
    ) -> Result<(), RestError> {
        let mut buf = self.buffer(req)?;
        let all = ids.iter().any(|id| id == "_all");
        // Every other cluster releases its own first: one that fails fails
        // the answer before any view here is released.
        let others = if all {
            remote::all_there::<remote::Released>(req, Method::Delete)?
        } else {
            Vec::new()
        };
        let targets = if all {
            let tag = req.continuation_tag();
            self.finished(&mut buf)?
                .into_iter()
                .map(|view| tag_view(&view.id, tag.as_deref()))
                .collect()
        } else {
            ids
        };
        // Every id is placed before any is released, so a map that stops
        // reading part way releases nothing; another cluster's ids are
        // released there, one question a cluster.
        let at = placed(req, &targets)?;
        let (there, answered) = released_elsewhere(req, &targets, &at)?;
        // ALLOC: one entry an id named or held here, at most MAX_IDS or the
        // views live here, and those other clusters answered, whose bytes
        // the request keeps reserved.
        let mut released: Vec<(String, bool)> = Vec::with_capacity(targets.len().min(MAX_IDS));
        for ((id, at), there) in targets.into_iter().zip(at).zip(there) {
            // One entry an id, as the Java's map has: a repeat is not
            // released twice.
            if released.iter().any(|(seen, _)| *seen == id) {
                continue;
            }
            if let Some(existed) = there {
                released.push((id, existed));
                continue;
            }
            // An id that is no id was never a view, so it is not found, not
            // a failure of the store; nor is one no cluster holds.
            let (own, _) = split_view_tag(&id);
            let existed = at == Continued::Here
                && looks_like_an_id(own)
                && self.pits.release(own, &mut buf).map_err(|e| failed(&e))?;
            if existed && let Some(hook) = self.on_release.get() {
                hook(own);
            }
            released.push((id, existed));
        }
        released.extend(
            others
                .into_iter()
                .flatten()
                .map(|e| (e.pit_id, e.successful)),
        );
        // Not found only when every cluster asked answered: one that could
        // not be asked leaves its ids answered not released.
        if !all && answered && released.iter().all(|(_, existed)| !existed) {
            let named: Vec<&str> = released.iter().map(|(id, _)| id.as_str()).collect();
            // ALLOC: error path; the ids named.
            return Err(refuse(
                404,
                "pit_not_found",
                format!("no such point in time: {}", named.join(", ")),
            ));
        }
        let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        out.write_all(b"{\"pits\":[")?;
        for (i, (id, existed)) in released.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            write!(out, "{{\"successful\":{existed},\"pit_id\":")?;
            write_json_str(&mut out, id)?;
            out.write_all(b"}")?;
        }
        out.write_all(b"]}")?;
        out.flush()?;
        out.finish()
    }

    /// `GET /_search/point_in_time/_all`.
    pub fn views(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let mut buf = self.buffer(req)?;
        let views = self.finished(&mut buf)?;
        let tag = req.continuation_tag();
        let now = (self.clock)();
        // Every other cluster's own views, asked before the answer starts.
        let there = remote::all_there::<remote::Listed>(req, Method::Get)?;
        let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        out.write_all(b"{\"pits\":[")?;
        let here = views.iter().map(|view| {
            let id = tag_view(&view.id, tag.as_deref());
            (id, view.expires_at_millis.saturating_sub(now), &view.index)
        });
        let others = there
            .iter()
            .flatten()
            .map(|e| (e.pit_id.clone(), e.keep_alive, &e.index));
        for (i, (id, keep_alive, index)) in here.chain(others).enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            out.write_all(b"{\"pit_id\":")?;
            write_json_str(&mut out, &id)?;
            write!(out, ",\"keep_alive\":{keep_alive},\"index\":")?;
            write_json_str(&mut out, index)?;
            out.write_all(b"}")?;
        }
        out.write_all(b"]}")?;
        out.flush()?;
        out.finish()
    }

    /// The live views that are finished: a capture still reading its
    /// manifests is not a view a caller took, and releasing it would drop the
    /// pin on the commits it is reading.
    fn finished(&self, buf: &mut [u8]) -> Result<Vec<oss_format::PointInTime>, RestError> {
        let mut live = self.pits.live(buf).map_err(|e| failed(&e))?;
        live.retain(|view| !view.capturing);
        Ok(live)
    }
}

#[cfg(feature = "reader")]
impl crate::search::ScrollViews for PitService {
    fn capture(
        &self,
        req: &mut Request<'_>,
        index: &str,
        keep_alive: u64,
        only: Option<&[u32]>,
    ) -> Result<oss_format::PointInTime, RestError> {
        let mut buf = self.buffer(req)?;
        self.pits
            .capture_shards(&self.descriptors, index, keep_alive, only, &mut buf)
            .map_err(|e| capture_refusal(index, e))
    }

    fn release(&self, req: &mut Request<'_>, ids: &[String]) -> Result<usize, RestError> {
        let mut buf = self.buffer(req)?;
        let mut freed: usize = 0;
        let here = placed_here(req, ids)?;
        for (id, here) in ids.iter().zip(here) {
            let (own, _) = split_view_tag(id);
            if here
                && looks_like_an_id(own)
                && self.pits.release(own, &mut buf).map_err(|e| failed(&e))?
            {
                freed = freed.saturating_add(1);
                if let Some(hook) = self.on_release.get() {
                    hook(own);
                }
            }
        }
        Ok(freed)
    }
}

/// The Java's answer for each way a capture is refused.
fn capture_refusal(index: &str, e: CaptureError) -> RestError {
    // ALLOC: error path; the answer's words.
    match e {
        CaptureError::NoSuchIndex => crate::get_route::index_not_found(index),
        CaptureError::IsAlias => unsupported(format!(
            "[{index}] is an alias of several indices, and a point in time here is taken over one index; take one over each of its indices"
        )),
        CaptureError::Restoring => refuse(503, "cluster_block_exception", e.to_string()),
        CaptureError::Unsupported(why) => unsupported(why),
        CaptureError::OnNodeDisks => unsupported(format!(
            "[{index}] keeps its segments on node disks (index.serverless.storage.mode [ebs]), whose holders keep only the newest commits, so a point in time or a scroll over it is not supported; page with search_after"
        )),
        CaptureError::NothingPublished(shard) => refuse(
            409,
            "nothing_published",
            format!(
                "shard {shard} of {index} has published nothing yet, so there is no commit to freeze"
            ),
        ),
        CaptureError::NoShardNamed => RestError::illegal_argument(format!(
            "[preference] names no shard of [{index}], and a scroll here pages over the shards it names"
        )),
        CaptureError::Replaced => refuse(409, "point_in_time_conflict", e.to_string()),
        CaptureError::Meta(e) => failed(&e),
    }
}

/// The routes of points in time, in the Java's spellings.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<PitService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/{index}/_search/point_in_time", "/{index}/_pit"] {
        let s = Arc::clone(&service);
        router = router.route(
            Method::Post,
            path,
            CREATE_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| s.create(req, resp),
        )?;
    }
    let s = Arc::clone(&service);
    router = router.route(
        Method::Delete,
        "/_search/point_in_time/_all",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| s.delete_all(req, resp),
    )?;
    for path in [
        "/_search/point_in_time",
        "/_search/point_in_time/{id}",
        "/_pit/{id}",
    ] {
        let s = Arc::clone(&service);
        router = router.route(
            Method::Delete,
            path,
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| s.delete(req, resp),
        )?;
    }
    let s = Arc::clone(&service);
    router.route(
        Method::Get,
        "/_search/point_in_time/_all",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| s.views(req, resp),
    )
}
