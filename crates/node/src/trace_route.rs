//! `GET /_trace/{trace_id}`: the spans this node holds for a trace.
//!
//! A node keeps its own spans in a bounded in-memory ring and nothing else
//! (docs/specs/request-tracing, ADR 0206): the answer is this node's view.
//! A client span's `detail` names the action it called, and the same trace
//! id on the other node answers for the other side.

use std::io::Write;

use oss_obs::span::Span;
use oss_obs::trace::TraceId;
use oss_rest::{
    Exception, JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};

/// Registers the route.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router) -> Result<Router, RouteError> {
    router.route(Method::Get, "/_trace/{trace_id}", &[], handle)
}

fn handle(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let text = req.path_param("trace_id").unwrap_or_default();
    let trace = TraceId::parse(&text).ok_or_else(|| {
        RestError::illegal_argument("a trace id is 32 lowercase hexadecimal digits")
    })?;
    let spans = oss_obs::ring::by_trace(trace);
    if spans.is_empty() {
        return Err(RestError::exception(
            404,
            Exception::new(
                "resource_not_found_exception",
                format!("no spans for trace [{trace}] on this node"),
            ),
        ));
    }
    // ALLOC: the answer, one line a span, bounded by the ring.
    let mut body = Vec::new();
    write_trace(&mut body, trace, &spans).map_err(|_| RestError::too_large())?;
    resp.send(200, JSON, &body)
}

/// Writes the answer for `trace`.
pub(crate) fn write_trace(
    out: &mut Vec<u8>,
    trace: TraceId,
    spans: &[Span],
) -> std::io::Result<()> {
    write!(out, "{{\"trace_id\":\"{trace}\",\"node\":")?;
    write_json_str(out, oss_obs::log::node().unwrap_or_default())?;
    out.extend_from_slice(b",\"spans\":[");
    for (i, span) in spans.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write!(out, "{{\"span_id\":\"{}\",\"parent_id\":", span.span_id)?;
        match span.parent_id {
            Some(parent) => write!(out, "\"{parent}\"")?,
            None => out.extend_from_slice(b"null"),
        }
        write!(out, ",\"name\":\"{}\",\"detail\":", span.name)?;
        write_json_str(out, &span.detail)?;
        write!(out, ",\"kind\":\"{}\",\"node\":", span.kind.name())?;
        write_json_str(out, &span.node)?;
        write!(
            out,
            ",\"start_unix_nanos\":{},\"duration_nanos\":{},\"error\":{},\"attrs\":{{",
            span.start_unix_nanos, span.duration_nanos, span.error
        )?;
        for (j, (key, value)) in span.attrs.iter().enumerate() {
            if j > 0 {
                out.push(b',');
            }
            write!(out, "\"{key}\":{value}")?;
        }
        out.extend_from_slice(b"}}");
    }
    out.extend_from_slice(b"]}");
    Ok(())
}
