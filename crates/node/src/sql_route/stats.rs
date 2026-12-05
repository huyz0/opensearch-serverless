//! `GET /_plugins/_sql/stats`: this node's statement counters under stock's
//! names (docs/specs/sql-stats/SPEC.md). Plain atomics, no store request.

use std::sync::atomic::{AtomicU64, Ordering};

use oss_rest::{JSON, Request, Response, RestError};

use super::SqlService;

/// What this node has answered since it started.
#[derive(Default)]
pub(super) struct Counters {
    total: AtomicU64,
    user_errors: AtomicU64,
    system_errors: AtomicU64,
}

impl Counters {
    /// Counts one answered statement by the status it was answered with.
    pub(super) fn record(&self, status: u16) {
        self.total.fetch_add(1, Ordering::Relaxed);
        match status {
            400..=499 => self.user_errors.fetch_add(1, Ordering::Relaxed),
            500..=599 => self.system_errors.fetch_add(1, Ordering::Relaxed),
            _ => 0,
        };
    }

    fn body(&self) -> String {
        let total = self.total.load(Ordering::Relaxed);
        format!(
            "{{\"failed_request_count_cb\":0,\"failed_request_count_cuserr\":{},\
             \"circuit_breaker\":0,\"request_total\":{total},\"request_count\":{total},\
             \"failed_request_count_syserr\":{}}}",
            self.user_errors.load(Ordering::Relaxed),
            self.system_errors.load(Ordering::Relaxed)
        )
    }
}

impl SqlService {
    /// The counters read: `request_count` equals `request_total` because the node
    /// keeps no interval, and the circuit-breaker fields stay 0.
    pub(super) fn stats(
        &self,
        _: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        resp.send(200, JSON, self.stats.body().as_bytes())
    }
}
