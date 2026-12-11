//! The OTLP/JSON body of a batch of spans (`ExportTraceServiceRequest`,
//! protobuf JSON mapping: ids as hex text, 64-bit numbers as decimal text).

use crate::log::escape;
use crate::span::{Kind, Span};
use std::fmt::Write as _;

fn kind_code(kind: Kind) -> u8 {
    match kind {
        Kind::Internal => 1,
        Kind::Server => 2,
        Kind::Client => 3,
    }
}

fn string(out: &mut String, text: &str) {
    out.push('"');
    escape(out, text);
    out.push('"');
}

fn attribute(out: &mut String, key: &str, value: &str, first: &mut bool) {
    if !*first {
        out.push(',');
    }
    *first = false;
    out.push_str("{\"key\":");
    string(out, key);
    out.push_str(",\"value\":{\"stringValue\":");
    string(out, value);
    out.push_str("}}");
}

fn int_attribute(out: &mut String, key: &str, value: u64, first: &mut bool) {
    if !*first {
        out.push(',');
    }
    *first = false;
    out.push_str("{\"key\":");
    string(out, key);
    let _ = write!(out, ",\"value\":{{\"intValue\":\"{value}\"}}}}");
}

/// Renders `spans`, recorded by `node`, as one export request.
pub fn render(spans: &[Span], node: &str) -> String {
    // ALLOC: one request body, a few hundred bytes a span, bounded by the batch.
    let mut out = String::with_capacity(spans.len().saturating_mul(384).saturating_add(512));
    out.push_str("{\"resourceSpans\":[{\"resource\":{\"attributes\":[");
    let mut first = true;
    attribute(
        &mut out,
        "service.name",
        "opensearch-serverless",
        &mut first,
    );
    attribute(&mut out, "service.instance.id", node, &mut first);
    out.push_str("]},\"scopeSpans\":[{\"scope\":{\"name\":\"oss-obs\"},\"spans\":[");
    for (i, span) in spans.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let end = span.start_unix_nanos.saturating_add(span.duration_nanos);
        let _ = write!(
            out,
            "{{\"traceId\":\"{}\",\"spanId\":\"{}\",",
            span.trace_id, span.span_id
        );
        if let Some(parent) = span.parent_id {
            let _ = write!(out, "\"parentSpanId\":\"{parent}\",");
        }
        out.push_str("\"name\":");
        string(&mut out, span.name);
        let _ = write!(
            out,
            ",\"kind\":{},\"startTimeUnixNano\":\"{}\",\"endTimeUnixNano\":\"{end}\",\"attributes\":[",
            kind_code(span.kind),
            span.start_unix_nanos
        );
        let mut first = true;
        if !span.detail.is_empty() {
            attribute(&mut out, "oss.detail", &span.detail, &mut first);
        }
        attribute(&mut out, "oss.node", &span.node, &mut first);
        for (key, value) in &span.attrs {
            int_attribute(&mut out, key, *value, &mut first);
        }
        out.push(']');
        if span.error {
            out.push_str(",\"status\":{\"code\":2}");
        }
        out.push('}');
    }
    out.push_str("]}]}]}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{SpanId, TraceId};

    fn span(error: bool) -> Span {
        Span {
            trace_id: TraceId::parse("4bf92f3577b34da6a3ce929d0e0e4736").expect("trace"),
            span_id: SpanId([1; 8]),
            parent_id: Some(SpanId([2; 8])),
            name: "transport.call",
            detail: "a\"b".to_owned(),
            kind: Kind::Client,
            node: "n1".to_owned(),
            start_unix_nanos: 100,
            duration_nanos: 50,
            attrs: vec![("bytes", 7)],
            error,
        }
    }

    #[test]
    fn a_batch_is_an_otlp_json_request() {
        let body = render(&[span(true), span(false)], "n1");
        assert!(body.starts_with(r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"opensearch-serverless"}},{"key":"service.instance.id","value":{"stringValue":"n1"}}]}"#), "{body}");
        assert!(body.contains(r#""traceId":"4bf92f3577b34da6a3ce929d0e0e4736","spanId":"0101010101010101","parentSpanId":"0202020202020202""#));
        assert!(body.contains(r#""kind":3,"startTimeUnixNano":"100","endTimeUnixNano":"150""#));
        assert!(body.contains(r#"{"key":"oss.detail","value":{"stringValue":"a\"b"}}"#));
        assert!(body.contains(r#"{"key":"bytes","value":{"intValue":"7"}}"#));
        assert_eq!(
            body.matches(r#""status":{"code":2}"#).count(),
            1,
            "only the failed span"
        );
        assert_eq!(body.matches("\"traceId\"").count(), 2);
    }

    #[test]
    fn kinds_map_to_the_otlp_codes_and_a_root_without_a_parent_omits_it() {
        assert_eq!(
            (
                kind_code(Kind::Internal),
                kind_code(Kind::Server),
                kind_code(Kind::Client)
            ),
            (1, 2, 3)
        );
        let mut s = span(false);
        s.parent_id = None;
        s.detail.clear();
        let body = render(&[s], "n");
        assert!(!body.contains("parentSpanId"));
        assert!(!body.contains("oss.detail"));
    }
}
