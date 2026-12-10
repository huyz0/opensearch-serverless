//! This node's request counters: how many requests of each kind it answered,
//! how many failed and how long they took, as a histogram. The series count
//! is fixed (a handful of kinds), never a label per index or tenant, and a
//! request pays two relaxed atomic adds.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oss_rest::{Method, RequestObserver};

/// What a request did, coarsely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `_search` and `_msearch`, with or without a template.
    Search,
    /// `_bulk`.
    Bulk,
    /// One document written, updated or deleted.
    Write,
    /// One document or several read by id.
    Get,
    /// Everything else.
    Other,
}

impl Kind {
    const ALL: [Kind; 5] = [
        Kind::Search,
        Kind::Bulk,
        Kind::Write,
        Kind::Get,
        Kind::Other,
    ];

    /// The label a series carries.
    pub(crate) fn label(self) -> &'static str {
        self.name()
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Search => "search",
            Kind::Bulk => "bulk",
            Kind::Write => "write",
            Kind::Get => "get",
            Kind::Other => "other",
        }
    }

    fn slot(self) -> usize {
        match self {
            Kind::Search => 0,
            Kind::Bulk => 1,
            Kind::Write => 2,
            Kind::Get => 3,
            Kind::Other => 4,
        }
    }
}

/// The kind of the request a route serves, from its method and pattern.
pub(crate) fn classify(method: Method, pattern: &str) -> Kind {
    if pattern.contains("_bulk") {
        Kind::Bulk
    } else if pattern.ends_with("/_search")
        || pattern.ends_with("/_search/template")
        || pattern.contains("_msearch")
    {
        Kind::Search
    } else if pattern.contains("_mget") {
        Kind::Get
    } else if pattern.contains("/_doc")
        || pattern.contains("/_create")
        || pattern.contains("/_update")
    {
        match method {
            Method::Get | Method::Head => Kind::Get,
            _ => Kind::Write,
        }
    } else {
        Kind::Other
    }
}

/// The upper bounds of the duration buckets, in milliseconds; a last bucket
/// takes the rest.
const BOUNDS_MS: [u64; 12] = [1, 5, 10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000];

/// What one kind has seen.
#[derive(Default)]
struct KindStats {
    failures: AtomicU64,
    sum_micros: AtomicU64,
    /// Requests by duration bucket, not cumulative; the last is `+Inf`.
    buckets: [AtomicU64; 13],
}

/// The request counters of one node.
#[derive(Default)]
pub struct RequestStats {
    kinds: [KindStats; 5],
    breakdown: super::request_breakdown::Breakdown,
}

impl RequestObserver for RequestStats {
    fn begin(&self, method: Method, pattern: &'static str) -> Option<Box<dyn std::any::Any>> {
        // A search and a get keep a tally of their time from here to their
        // answer; one that already has a scope keeps it.
        if !matches!(classify(method, pattern), Kind::Search | Kind::Get)
            || oss_blob::cost::capture().is_some()
        {
            return None;
        }
        // ALLOC: one small counter set a search or get, freed with it.
        let tally = oss_blob::cost::RequestCost::new();
        Some(Box::new(oss_blob::cost::enter(Some(tally))))
    }

    fn observed(&self, method: Method, pattern: &'static str, status: u16, elapsed: Duration) {
        let kind = classify(method, pattern);
        if let Some(tally) = oss_blob::cost::capture() {
            self.breakdown.record(kind, &tally);
        }
        let stats = &self.kinds[kind.slot()];
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let at = BOUNDS_MS
            .iter()
            .position(|ms| micros <= ms.saturating_mul(1_000))
            .unwrap_or(BOUNDS_MS.len());
        stats.buckets[at].fetch_add(1, Ordering::Relaxed);
        stats.sum_micros.fetch_add(micros, Ordering::Relaxed);
        if status >= 500 {
            stats.failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// `1234567` microseconds as `1.234567`.
fn seconds(micros: u64) -> String {
    // ALLOC: one short number a sample.
    format!(
        "{}.{:06}",
        micros.checked_div(1_000_000).unwrap_or(0),
        micros.checked_rem(1_000_000).unwrap_or(0)
    )
}

impl RequestStats {
    /// The families, in the Prometheus text format.
    pub(crate) fn render(&self, out: &mut Vec<u8>) -> std::io::Result<()> {
        self.breakdown.render(out)?;
        self.render_counts(out)
    }

    fn render_counts(&self, out: &mut Vec<u8>) -> std::io::Result<()> {
        let help = |out: &mut Vec<u8>, name: &str, kind: &str, text: &str| {
            writeln!(out, "# HELP {name} {text}")?;
            writeln!(out, "# TYPE {name} {kind}")
        };
        let seen: Vec<(Kind, [u64; 13])> = Kind::ALL // ALLOC: five kinds a scrape.
            .iter()
            .map(|k| {
                let mut counts = [0u64; 13];
                for (c, b) in counts.iter_mut().zip(&self.kinds[k.slot()].buckets) {
                    *c = b.load(Ordering::Relaxed);
                }
                (*k, counts)
            })
            .collect();
        help(
            out,
            "oss_http_requests_total",
            "counter",
            "Requests this node answered, by kind.",
        )?;
        for (kind, counts) in &seen {
            let total = counts.iter().fold(0u64, |a, c| a.saturating_add(*c));
            writeln!(
                out,
                "oss_http_requests_total{{kind=\"{}\"}} {total}",
                kind.name()
            )?;
        }
        help(
            out,
            "oss_http_request_failures_total",
            "counter",
            "Requests this node answered with a 5xx status, by kind.",
        )?;
        for (kind, _) in &seen {
            let failed = self.kinds[kind.slot()].failures.load(Ordering::Relaxed);
            writeln!(
                out,
                "oss_http_request_failures_total{{kind=\"{}\"}} {failed}",
                kind.name()
            )?;
        }
        help(
            out,
            "oss_http_request_duration_seconds",
            "histogram",
            "Time the handler took, by kind.",
        )?;
        for (kind, counts) in &seen {
            let name = kind.name();
            let mut running = 0u64;
            for (i, count) in counts.iter().enumerate() {
                running = running.saturating_add(*count);
                let le = BOUNDS_MS
                    .get(i)
                    .map_or_else(|| "+Inf".to_owned(), |ms| seconds(ms.saturating_mul(1_000)));
                writeln!(
                    out,
                    "oss_http_request_duration_seconds_bucket{{kind=\"{name}\",le=\"{le}\"}} {running}"
                )?;
            }
            let sum = self.kinds[kind.slot()].sum_micros.load(Ordering::Relaxed);
            writeln!(
                out,
                "oss_http_request_duration_seconds_sum{{kind=\"{name}\"}} {}",
                seconds(sum)
            )?;
            writeln!(
                out,
                "oss_http_request_duration_seconds_count{{kind=\"{name}\"}} {running}"
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(stats: &RequestStats, method: Method, pattern: &'static str, status: u16, ms: u64) {
        stats.observed(method, pattern, status, Duration::from_millis(ms));
    }

    #[test]
    fn routes_fall_into_their_kinds() {
        let cases = [
            (Method::Post, "/{index}/_search", Kind::Search),
            (Method::Get, "/_msearch", Kind::Search),
            (Method::Post, "/{index}/_search/template", Kind::Search),
            (Method::Post, "/{index}/_bulk", Kind::Bulk),
            (Method::Put, "/{index}/_doc/{id}", Kind::Write),
            (Method::Delete, "/{index}/_doc/{id}", Kind::Write),
            (Method::Post, "/{index}/_update/{id}", Kind::Write),
            (Method::Get, "/{index}/_doc/{id}", Kind::Get),
            (Method::Head, "/{index}/_doc/{id}", Kind::Get),
            (Method::Post, "/_mget", Kind::Get),
            (Method::Get, "/_cluster/health", Kind::Other),
            (Method::Post, "/{index}/_search/scroll", Kind::Other),
        ];
        for (method, pattern, kind) in cases {
            assert_eq!(classify(method, pattern), kind, "{pattern}");
        }
    }

    #[test]
    fn a_duration_lands_in_the_first_bucket_that_holds_it() {
        let stats = RequestStats::default();
        at(&stats, Method::Post, "/{index}/_search", 200, 1);
        at(&stats, Method::Post, "/{index}/_search", 200, 2);
        at(&stats, Method::Post, "/{index}/_search", 200, 10_000);
        at(&stats, Method::Post, "/{index}/_search", 200, 10_001);
        let counts: Vec<u64> = stats.kinds[0]
            .buckets
            .iter()
            .map(|b| b.load(Ordering::Relaxed))
            .collect();
        assert_eq!(counts, [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1]);
    }

    #[test]
    fn a_search_gets_a_scope_that_ends_with_its_guard_and_others_get_none() {
        let stats = RequestStats::default();
        assert!(oss_blob::cost::capture().is_none());
        assert!(stats.begin(Method::Get, "/_cluster/health").is_none());
        let held = stats.begin(Method::Post, "/{index}/_search");
        assert!(held.is_some());
        assert!(oss_blob::cost::capture().is_some());
        // A request that already has a scope keeps it.
        assert!(stats.begin(Method::Post, "/{index}/_search").is_none());
        stats.observed(
            Method::Post,
            "/{index}/_search",
            200,
            Duration::from_millis(1),
        );
        drop(held);
        assert!(oss_blob::cost::capture().is_none());
    }

    #[test]
    fn only_a_5xx_status_is_a_failure() {
        let stats = RequestStats::default();
        for status in [200, 404, 429, 499, 500, 503] {
            at(&stats, Method::Get, "/_cluster/health", status, 1);
        }
        assert_eq!(stats.kinds[4].failures.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn the_histogram_is_cumulative_with_its_sum_and_count() {
        let stats = RequestStats::default();
        at(&stats, Method::Post, "/_bulk", 200, 3);
        at(&stats, Method::Post, "/_bulk", 500, 40);
        let mut out = Vec::new();
        stats.render(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        for line in [
            "oss_http_requests_total{kind=\"bulk\"} 2",
            "oss_http_request_failures_total{kind=\"bulk\"} 1",
            "oss_http_request_duration_seconds_bucket{kind=\"bulk\",le=\"0.001000\"} 0",
            "oss_http_request_duration_seconds_bucket{kind=\"bulk\",le=\"0.005000\"} 1",
            "oss_http_request_duration_seconds_bucket{kind=\"bulk\",le=\"0.025000\"} 1",
            "oss_http_request_duration_seconds_bucket{kind=\"bulk\",le=\"0.050000\"} 2",
            "oss_http_request_duration_seconds_bucket{kind=\"bulk\",le=\"+Inf\"} 2",
            "oss_http_request_duration_seconds_sum{kind=\"bulk\"} 0.043000",
            "oss_http_request_duration_seconds_count{kind=\"bulk\"} 2",
            "oss_http_requests_total{kind=\"search\"} 0",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }
}
