//! The tracing and log-level settings the cluster register may change while
//! a node runs (docs/specs/request-tracing, ADR 0206). They set the switches
//! of `oss-obs`; tracing is off by default and then costs a header parse.

use oss_types::settings::{
    BoolSetting, ChoiceSetting, IntSetting, Scope, Setting, Source, StrSetting,
};

/// `serverless.tracing.enabled`: whether this node records spans at all.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.tracing.enabled",
    false,
    Scope::Node,
    "Record spans for requests: sampled ones, and slow ones as a root span. Off, a request \
     only carries its trace id and allocates no span.",
)
.dynamic();

/// `serverless.tracing.sample_per_million`: head sampling of requests that
/// arrive without a sampled `traceparent`.
pub const SAMPLE_PER_MILLION: IntSetting = IntSetting::new(
    "serverless.tracing.sample_per_million",
    0,
    0,
    1_000_000,
    Scope::Node,
    "How many requests in a million are traced when they arrive without a trace decision; a \
     request that arrives with a sampled traceparent is always traced.",
)
.dynamic();

/// `serverless.tracing.slow_millis`: the duration from which an unsampled
/// request keeps its root span in the local ring.
pub const SLOW_MILLIS: IntSetting = IntSetting::new(
    "serverless.tracing.slow_millis",
    1_000,
    0,
    3_600_000,
    Scope::Node,
    "A request that takes at least this many milliseconds keeps its root span in this node's \
     ring even when it was not sampled; 0 keeps every request's.",
)
.dynamic();

/// `serverless.tracing.ring_spans`: how many spans the local ring holds.
pub const RING_SPANS: IntSetting = IntSetting::new(
    "serverless.tracing.ring_spans",
    4_096,
    0,
    100_000,
    Scope::Node,
    "How many recent spans this node keeps for GET /_trace/{id}; the oldest go first. A span \
     holds about 400 bytes, so the ring is at most about 40 MB.",
)
.dynamic();

/// `serverless.tracing.otlp_endpoint`: the collector spans are sent to.
pub const OTLP_ENDPOINT: StrSetting = StrSetting::new(
    "serverless.tracing.otlp_endpoint",
    "",
    Scope::Node,
    "The OTLP/HTTP collector spans are exported to, `http://host:port` (a sidecar); empty \
     exports nothing and starts no exporter thread. The node connects to whatever host this \
     names, so only an operator who may change cluster settings should be able to set it.",
)
.dynamic();

/// `serverless.tracing.export_queue_spans`: the exporter's bound.
pub const EXPORT_QUEUE_SPANS: IntSetting = IntSetting::new(
    "serverless.tracing.export_queue_spans",
    2_048,
    0,
    100_000,
    Scope::Node,
    "How many spans wait for the collector; a full queue drops new spans and counts them in \
     oss_trace_spans_dropped_total, and a request never waits. A span holds about 400 bytes, \
     so the queue is at most about 40 MB.",
)
.dynamic();

/// `serverless.log.level`: the most verbose level written.
pub const LOG_LEVEL: ChoiceSetting = ChoiceSetting::new(
    "serverless.log.level",
    "info",
    &["error", "warn", "info", "debug"],
    Scope::Node,
    "The most verbose level this node's structured log writes.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ENABLED.setting(),
    SAMPLE_PER_MILLION.setting(),
    SLOW_MILLIS.setting(),
    RING_SPANS.setting(),
    OTLP_ENDPOINT.setting(),
    EXPORT_QUEUE_SPANS.setting(),
    LOG_LEVEL.setting(),
];

/// Puts the settings `source` names in force: a value out of bounds keeps the
/// one in force and is logged.
pub fn apply(source: &dyn Source) {
    fn keep(setting: &'static str, why: &str) {
        oss_obs::warn!(
            "cluster setting refused, the one in force is kept",
            setting = setting,
            why = why
        );
    }
    let int = |s: &IntSetting| match s.get(source) {
        Ok(v) => u64::try_from(v).ok(),
        Err(e) => {
            keep(s.setting().key, &e.message);
            None
        }
    };
    match ENABLED.get(source) {
        Ok(on) => oss_obs::config::set_enabled(on),
        Err(e) => keep(ENABLED.setting().key, &e.message),
    }
    if let Some(v) = int(&SAMPLE_PER_MILLION) {
        oss_obs::config::set_sample_per_million(v);
    }
    if let Some(v) = int(&SLOW_MILLIS) {
        oss_obs::config::set_slow_millis(v);
    }
    if let Some(v) = int(&RING_SPANS) {
        oss_obs::config::set_ring_spans(usize::try_from(v).unwrap_or(usize::MAX));
    }
    if let Some(v) = int(&EXPORT_QUEUE_SPANS) {
        oss_obs::export::set_queue_spans(usize::try_from(v).unwrap_or(usize::MAX));
    }
    apply_endpoint(OTLP_ENDPOINT.get(source));
    match LOG_LEVEL.get(source).map(oss_obs::log::Level::parse) {
        Ok(Some(level)) => oss_obs::log::set_max_level(level),
        Ok(None) => {}
        Err(e) => keep(LOG_LEVEL.setting().key, &e.message),
    }
}

/// Starts, repoints or stops the exporter for `url`; an unusable URL keeps
/// the exporter as it is.
fn apply_endpoint(url: &str) {
    if url.trim().is_empty() {
        if oss_obs::export::exporting() {
            oss_obs::export::configure(None);
        }
        return;
    }
    match oss_obs::export::Endpoint::parse(url) {
        Ok(endpoint) => {
            if oss_obs::export::current().as_ref() != Some(&endpoint) {
                oss_obs::export::configure(Some(endpoint));
            }
        }
        Err(why) => oss_obs::warn!(
            "the OTLP endpoint is unusable, the exporter is unchanged",
            why = &why
        ),
    }
}

/// The tracing counters in the Prometheus text format.
pub(super) fn render_metrics(out: &mut Vec<u8>) -> std::io::Result<()> {
    use std::io::Write as _;
    for (name, kind, help, value) in [
        (
            "oss_trace_spans_dropped_total",
            "counter",
            "Spans dropped because the export queue was full.",
            oss_obs::export::dropped(),
        ),
        (
            "oss_trace_spans_exported_total",
            "counter",
            "Spans the OTLP collector accepted.",
            oss_obs::export::exported(),
        ),
        (
            "oss_trace_spans_failed_total",
            "counter",
            "Spans lost because a request to the OTLP collector failed.",
            oss_obs::export::failed(),
        ),
        (
            "oss_trace_ring_evicted_total",
            "counter",
            "Spans pushed out of this node's ring by newer ones.",
            oss_obs::ring::evicted(),
        ),
        (
            "oss_trace_export_queued",
            "gauge",
            "Spans waiting for the OTLP collector.",
            oss_obs::export::queued() as u64,
        ),
    ] {
        super::family(out, name, kind, help)?;
        writeln!(out, "{name} {value}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn source(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// The switches are process-wide: these tests take turns.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_ring_or_queue_past_its_byte_bound_is_refused_and_keeps_the_one_in_force() {
        let _t = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        apply(&source(&[
            ("serverless.tracing.ring_spans", "100000"),
            ("serverless.tracing.export_queue_spans", "100000"),
        ]));
        assert_eq!(oss_obs::config::ring_spans(), 100_000);
        apply(&source(&[
            ("serverless.tracing.ring_spans", "100001"),
            ("serverless.tracing.export_queue_spans", "100001"),
        ]));
        assert_eq!(oss_obs::config::ring_spans(), 100_000, "100,001 refused");
        apply(&source(&[]));
    }

    #[test]
    fn the_register_drives_the_switches_and_a_bad_value_keeps_the_one_in_force() {
        let _t = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        apply(&source(&[
            ("serverless.tracing.enabled", "true"),
            ("serverless.tracing.sample_per_million", "1000000"),
            ("serverless.tracing.slow_millis", "250"),
            ("serverless.tracing.ring_spans", "17"),
            ("serverless.tracing.export_queue_spans", "5"),
            ("serverless.log.level", "debug"),
        ]));
        assert!(oss_obs::config::enabled());
        assert!(oss_obs::config::sample_new_request());
        assert_eq!(
            (
                oss_obs::config::slow_millis(),
                oss_obs::config::ring_spans()
            ),
            (250, 17)
        );
        assert!(oss_obs::log::enabled(oss_obs::log::Level::Debug));
        apply(&source(&[
            ("serverless.tracing.enabled", "maybe"),
            ("serverless.tracing.slow_millis", "-4"),
            ("serverless.log.level", "loud"),
        ]));
        assert!(oss_obs::config::enabled(), "the refused `maybe` kept it on");
        assert_eq!(
            oss_obs::config::slow_millis(),
            250,
            "the refused -4 kept 250"
        );
        assert!(
            oss_obs::log::enabled(oss_obs::log::Level::Debug),
            "the refused level kept debug"
        );
        // An unset register restores the defaults.
        apply(&source(&[]));
        assert!(!oss_obs::config::enabled());
        assert!(!oss_obs::config::sample_new_request());
        assert_eq!(
            (
                oss_obs::config::slow_millis(),
                oss_obs::config::ring_spans()
            ),
            (1_000, 4_096)
        );
        assert!(!oss_obs::log::enabled(oss_obs::log::Level::Debug));
    }

    #[test]
    fn the_counters_are_prometheus_text() {
        let mut out = Vec::new();
        render_metrics(&mut out).expect("renders");
        let text = String::from_utf8(out).expect("text");
        for name in [
            "oss_trace_spans_dropped_total",
            "oss_trace_spans_exported_total",
            "oss_trace_spans_failed_total",
            "oss_trace_ring_evicted_total",
            "oss_trace_export_queued",
        ] {
            assert!(text.contains(&format!("# TYPE {name} ")), "{name}");
            assert!(
                text.lines().any(|l| l.starts_with(&format!("{name} "))),
                "{name}"
            );
        }
    }

    #[test]
    fn the_endpoint_starts_and_stops_the_exporter_and_an_unusable_one_changes_nothing() {
        let _t = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        apply(&source(&[]));
        assert!(!oss_obs::export::exporting());
        apply(&source(&[(
            "serverless.tracing.otlp_endpoint",
            "http://127.0.0.1:9",
        )]));
        assert!(oss_obs::export::exporting());
        apply(&source(&[(
            "serverless.tracing.otlp_endpoint",
            "https://nope",
        )]));
        assert!(
            oss_obs::export::exporting(),
            "an unusable URL keeps the exporter"
        );
        apply(&source(&[]));
        assert!(!oss_obs::export::exporting());
    }
}
