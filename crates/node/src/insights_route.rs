//! `GET /_insights/top_queries`: the slowest recent searches of this node,
//! each with where its time went (`docs/specs/query-insights`), and the hook
//! that records a `_search` into them. Follows stock's top queries answer.

use std::borrow::Cow;
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_blob::cost::{self, Part};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use super::SearchService;
use super::insights::{self, Filter, Limits, Metric, Probe, Record};
use super::insights_live::{self, Start as LiveStart};
use super::insights_merge::GroupBy;
use super::insights_setting as set;
use oss_transport::actions::insights::InsightsRequest;

/// The longest index expression or opaque id a record keeps, in bytes.
const TEXT_CAP: usize = 128;

fn cut(text: &str) -> String {
    let mut end = text.len().min(TEXT_CAP);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default().to_owned() // ALLOC: TEXT_CAP, only for a kept record.
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Handles one `_search` and notes it in the insights when they are on.
    pub fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        // The tenant of the index is named once the request is read: set it on
        // the request context so its logs and spans carry it.
        if let Some(tenant) = req
            .path_param("index")
            .and_then(|p| self.slots.get().and_then(|g| g.tenant_of(&p)))
        {
            oss_obs::context::set_tenant(&tenant);
        }
        let control = super::stop::Control::new();
        self.limit(req, &control);
        let _limits = super::stop::install(&control);
        // Tracked whether or not insights are on: the table is also what lists
        // and cancels a search as a task.
        let _running = self.track(req, &control, false);
        let Some(limits) = self.insight_limits() else {
            return self.handle_pressured(req, resp);
        };
        let _note = insights::arm_body();
        let started = Instant::now();
        let result = self.handle_pressured(req, resp);
        let status = result
            .as_ref()
            .err()
            .map_or_else(|| resp.status(), RestError::status);
        self.note_insight(req, &limits, status, started);
        result
    }

    /// The node's running searches, as the task registry reads and cancels
    /// them.
    #[must_use]
    pub fn live_tasks(&self) -> Arc<dyn crate::search_task::SearchTasks> {
        Arc::clone(&self.live) as _
    }

    /// Puts the search `control` bounds in the live table, as a task, unless
    /// the table is full or switched off; the guard takes it out.
    pub(super) fn track(
        &self,
        req: &Request<'_>,
        control: &Arc<super::stop::Control>,
        msearch: bool,
    ) -> insights_live::Running {
        let max = usize::try_from(self.node_int(&set::LIVE_MAX_TRACKED)).unwrap_or(0);
        self.live.begin(max, || {
            let mut start = self.live_start(req);
            start.msearch = msearch;
            start.control = Some(Arc::clone(control));
            start
        })
    }

    /// Sets the time limits of the search `control` bounds: `cancel_after_time_interval`
    /// (the URL's, else the node setting) and the node's default `timeout`; the
    /// body's `timeout`, read later, replaces the default.
    fn limit(&self, req: &Request<'_>, control: &super::stop::Control) {
        use super::stop::{CANCEL_AFTER_MILLIS, DEFAULT_TIMEOUT_MILLIS, limits_of};
        let node = |s| u64::try_from(self.node_int(s)).unwrap_or(0);
        let url = req.param("cancel_after_time_interval");
        let (cancel_after, timeout) = limits_of(
            url.as_deref(),
            node(&CANCEL_AFTER_MILLIS),
            node(&DEFAULT_TIMEOUT_MILLIS),
        );
        control.set_cancel_after(cancel_after);
        control.set_timeout(timeout);
    }

    /// The limits the settings give, none while insights are off.
    pub(super) fn insight_limits(&self) -> Option<Limits> {
        if !self.node_bool(&set::ENABLED) {
            return None;
        }
        let int = |s| usize::try_from(self.node_int(s)).unwrap_or(0);
        Some(Limits {
            window_millis: u64::try_from(self.node_int(&set::WINDOW_MILLIS)).unwrap_or(60_000),
            windows: int(&set::WINDOWS),
            top_n: int(&set::TOP_N_SIZE).max(1),
            tenants: int(&set::TRACKED_TENANTS),
        })
    }

    fn note_insight(&self, req: &Request<'_>, limits: &Limits, status: u16, started: Instant) {
        let body = insights::take_body();
        let measured = cost::capture();
        let tally = measured.clone().unwrap_or_default();
        let took = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let path = req.path_param("index");
        // A search that failed names no tenant: a mistyped path is no tenant.
        let tenant = path
            .as_deref()
            .filter(|_| status < 400)
            .and_then(|p| self.slots.get().and_then(|g| g.tenant_of(p)))
            .map(|t| cut(&t))
            .unwrap_or_default();
        let store = tally.part_nanos(Part::Store);
        let bytes = tally.bytes_read();
        let probe = Probe {
            values: [took, store, bytes],
            tenant: &tenant,
        };
        self.insights.offer(self.wall_millis(), limits, &probe, || {
            let (coordinate, wait) = tally
                .coordinate_nanos()
                .map_or((took, 0), |c| (c, tally.fan_out_nanos()));
            Record {
                at_millis: self.wall_millis(),
                node_id: self.node_id.clone(), // ALLOC: only for a kept record.
                took_nanos: took,
                coordinate_nanos: coordinate.min(took),
                shard_wait_nanos: wait,
                reduce_nanos: took.saturating_sub(coordinate).saturating_sub(wait),
                source: tally.source_label(),
                store_nanos: store,
                gets: tally.requests(oss_blob::S3Op::Get),
                get_ranges: tally.requests(oss_blob::S3Op::GetRange),
                heads: tally.requests(oss_blob::S3Op::Head),
                bytes,
                status,
                indices: cut(path.as_deref().unwrap_or("")),
                tenant: tenant.clone(), // ALLOC: only for a kept record.
                opaque_id: cut(req.header("x-opaque-id").unwrap_or("")),
                trace_id: current_trace(),
                body,
            }
        });
    }

    pub(super) fn wall_millis(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
    }

    fn handle_top_queries(
        &self,
        req: &Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let kind = req.param("type").unwrap_or_else(|| "latency".into());
        let metric = Metric::parse(&kind).ok_or_else(|| {
            RestError::illegal_argument(format!(
                "type [{kind}] is not supported; use latency, io or bytes"
            ))
        })?;
        let (ask, local, group) = read_params(req, metric.name())?;
        let out = self.cluster_top(&ask, metric, local, group)?;
        resp.send(200, JSON, &out)
    }

    fn handle_live_queries(
        &self,
        req: &Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (ask, local, group) = read_params(req, "live")?;
        let out = self.cluster_live(&ask, local, group)?;
        resp.send(200, JSON, &out)
    }

    /// What a running search says about itself, for the live table.
    fn live_start(&self, req: &Request<'_>) -> LiveStart {
        let path = req.path_param("index");
        LiveStart {
            at_millis: self.wall_millis(),
            indices: cut(path.as_deref().unwrap_or("")),
            tenant: path
                .as_deref()
                .and_then(|p| self.slots.get().and_then(|g| g.tenant_of(p)))
                .map(|t| cut(&t))
                .unwrap_or_default(),
            opaque_id: cut(req.header("x-opaque-id").unwrap_or("")),
            trace_id: current_trace(),
            tally: cost::capture(),
            msearch: false,
            // ALLOC: one user name a tracked search.
            owner: Some(req.principal().unwrap_or_default().to_owned()),
            control: None,
            peer: oss_rest::peer::current(),
        }
    }

    /// This node's running searches for `ask`, as the body of a `local=true`
    /// answer.
    pub(super) fn live_body(&self, ask: &InsightsRequest) -> Vec<u8> {
        let filter = Filter {
            tenant: (!ask.tenant.is_empty()).then_some(ask.tenant.as_str()),
            opaque_id: (!ask.opaque_id.is_empty()).then_some(ask.opaque_id.as_str()),
            trace_id: (!ask.trace_id.is_empty()).then_some(ask.trace_id.as_str()),
        };
        let size = usize::try_from(ask.size).unwrap_or(1_000);
        self.live.body(&self.node_id, &filter, size)
    }

    /// This node's own records for `ask`, as the body of a `local=true` answer.
    pub(super) fn local_body(&self, ask: &InsightsRequest, metric: Metric) -> Vec<u8> {
        let filter = Filter {
            tenant: (!ask.tenant.is_empty()).then_some(ask.tenant.as_str()),
            opaque_id: (!ask.opaque_id.is_empty()).then_some(ask.opaque_id.as_str()),
            trace_id: (!ask.trace_id.is_empty()).then_some(ask.trace_id.as_str()),
        };
        let size = usize::try_from(ask.size).unwrap_or(1_000);
        let found = if let Some(limits) = self.insight_limits() {
            self.insights
                .top(self.wall_millis(), &limits, metric, &filter, size)
        } else {
            Vec::new()
        };
        // ALLOC: the body, bounded by `size` records.
        let mut out = Vec::new();
        out.extend_from_slice(b"{\"top_queries\":[");
        for (i, rec) in found.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            // A write to a Vec cannot fail.
            let _ = write_record(&mut out, rec);
        }
        out.extend_from_slice(b"]}");
        out
    }
}

/// The `size`, filters, `local` and `group_by` of a request, as a call to
/// ask for `metric`.
fn read_params(
    req: &Request<'_>,
    metric: &str,
) -> Result<(InsightsRequest, bool, Option<GroupBy>), RestError> {
    let size = match req.param("size") {
        None => 10,
        Some(n) => n
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=1_000).contains(n))
            .ok_or_else(|| RestError::illegal_argument("size must be 1 to 1000"))?,
    };
    let local = req.param("local").is_some_and(|v| v == "true");
    let group = match req.param("group_by") {
        None => None,
        Some(g) => Some(GroupBy::parse(&g).ok_or_else(|| {
            RestError::illegal_argument(format!(
                "group_by [{g}] is not supported; use tenant or opaque_id"
            ))
        })?),
    };
    let ask = InsightsRequest {
        metric: metric.to_owned(), // ALLOC: one short name a request.
        size,
        tenant: req.param("tenant").map(Cow::into_owned).unwrap_or_default(),
        opaque_id: req
            .param("opaque_id")
            .map(Cow::into_owned)
            .unwrap_or_default(),
        trace_id: trace_param(req)?,
    };
    Ok((ask, local, group))
}

/// The trace id of the request this thread serves, empty when it has none.
fn current_trace() -> String {
    // ALLOC: 32 bytes, for a kept record or a tracked search.
    oss_obs::context::trace_id()
        .map(|t| t.to_string())
        .unwrap_or_default()
}

/// The `trace_id` parameter, lower-cased: empty for none, else 32 hex digits.
fn trace_param(req: &Request<'_>) -> Result<String, RestError> {
    let Some(raw) = req.param("trace_id") else {
        return Ok(String::new());
    };
    let id = raw.to_ascii_lowercase();
    if id.is_empty() || (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
        Ok(id)
    } else {
        Err(RestError::illegal_argument(
            "trace_id must be 32 hexadecimal digits",
        ))
    }
}

/// Stock's top query entry for `r`, with this node's breakdown beside it.
fn write_record(out: &mut Vec<u8>, r: &Record) -> std::io::Result<()> {
    let ms = |n: u64| {
        n.saturating_add(500_000)
            .checked_div(1_000_000)
            .unwrap_or(0)
    };
    write!(out, "{{\"timestamp\":{},\"node_id\":", r.at_millis)?;
    write_json_str(out, &r.node_id)?;
    out.extend_from_slice(b",\"indices\":[");
    for (i, name) in r.indices.split(',').filter(|n| !n.is_empty()).enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write_json_str(out, name)?;
    }
    out.extend_from_slice(b"],\"source\":");
    write_json_str(out, &r.body)?;
    write!(
        out,
        ",\"search_type\":\"query_then_fetch\",\"measurements\":{{\
         \"latency\":{{\"number\":{},\"count\":1,\"aggregationType\":\"NONE\"}},\
         \"io\":{{\"number\":{},\"count\":1,\"aggregationType\":\"NONE\"}},\
         \"bytes\":{{\"number\":{},\"count\":1,\"aggregationType\":\"NONE\"}}}},\
         \"phase_latency_map\":{{\"coordinate\":{},\"shard_wait\":{},\"reduce\":{}}},\
         \"labels\":{{\"X-Opaque-Id\":",
        ms(r.took_nanos),
        ms(r.store_nanos),
        r.bytes,
        ms(r.coordinate_nanos),
        ms(r.shard_wait_nanos),
        ms(r.reduce_nanos),
    )?;
    write_json_str(out, &r.opaque_id)?;
    write!(
        out,
        "}},\"x_serverless\":{{\"status\":{},\"source\":\"{}\",\"took_in_nanos\":{},\
         \"coordinate_in_nanos\":{},\"shard_wait_in_nanos\":{},\"reduce_in_nanos\":{},\
         \"store\":{{\"time_in_nanos\":{},\"get\":{},\"get_range\":{},\"head\":{},\"bytes_read\":{}}},\
         \"tenant\":",
        r.status,
        r.source,
        r.took_nanos,
        r.coordinate_nanos,
        r.shard_wait_nanos,
        r.reduce_nanos,
        r.store_nanos,
        r.gets,
        r.get_ranges,
        r.heads,
        r.bytes,
    )?;
    write_json_str(out, &r.tenant)?;
    out.extend_from_slice(b",\"trace_id\":");
    write_json_str(out, &r.trace_id)?;
    out.extend_from_slice(b"}}");
    Ok(())
}

/// The insights routes.
///
/// # Errors
///
/// A route registered twice.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let live = Arc::clone(&service);
    insights_live::disconnect::start(&service);
    router
        .route(
            Method::Get,
            "/_insights/top_queries",
            &[
                "type",
                "size",
                "tenant",
                "opaque_id",
                "trace_id",
                "local",
                "group_by",
            ],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                service.handle_top_queries(req, resp)
            },
        )?
        .route(
            Method::Get,
            "/_insights/live_queries",
            &[
                "size",
                "tenant",
                "opaque_id",
                "trace_id",
                "local",
                "group_by",
            ],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                live.handle_live_queries(req, resp)
            },
        )
}
