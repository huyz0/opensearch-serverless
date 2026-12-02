//! The refresh tick as a kind on the shared job loop: once an hour it lists the
//! datasources, and a worker claims the slot of each and refreshes it.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use super::Ip2Geo;
use crate::job_loop::JobKind;

/// The tenant the refreshes are charged to on the pool.
pub const TENANT: &str = "_default_";

/// One datasource to try at a slot.
#[derive(Clone, Debug)]
pub struct Refresh {
    name: String,
    endpoint: String,
    interval_days: u64,
}

/// The datasource refresh kind: lists at most once a `period_ms`.
pub struct RefreshKind {
    service: Arc<Ip2Geo>,
    period_ms: i64,
    /// When the datasources were last listed; 0 before the first pass.
    last: AtomicI64,
}

impl RefreshKind {
    /// A kind over `service`, listing every `period_ms`. Takes the hourly tick
    /// over from the node's own ticker thread.
    #[must_use]
    pub fn adopt(service: &Arc<Ip2Geo>, period_ms: i64) -> Self {
        service.adopted.store(true, Ordering::Relaxed);
        Self {
            service: Arc::clone(service),
            period_ms: period_ms.max(1),
            last: AtomicI64::new(0),
        }
    }
}

impl JobKind for RefreshKind {
    type Item = Refresh;

    fn name(&self) -> &'static str {
        "ip2geo"
    }

    /// Lists every datasource once a period (one read of the schedule and one
    /// of each definition, as the ticker did); a pass between makes no request.
    /// The first pass only starts the clock, so a node does not list at boot.
    fn collect(&self, now_ms: i64, _live: &[&str]) -> Vec<Refresh> {
        let last = self.last.load(Ordering::Relaxed);
        if last == 0 {
            self.last.store(now_ms.max(1), Ordering::Relaxed);
            return Vec::new();
        }
        if now_ms.saturating_sub(last) < self.period_ms {
            return Vec::new();
        }
        self.last.store(now_ms, Ordering::Relaxed);
        let Ok(names) = self.service.schedule.names() else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for name in names {
            match self.service.sources.get(&name) {
                Ok(Some(def)) => items.push(Refresh {
                    name,
                    endpoint: def.endpoint,
                    interval_days: def.update_interval_in_days,
                }),
                Ok(None) => {
                    let _ = self.service.schedule.unregister(&name);
                }
                Err(_) => {}
            }
        }
        items
    }

    fn tenant(&self, _: &Refresh) -> String {
        TENANT.to_owned()
    }

    /// Claims the slot (one compare-and-swap) and, if this node wins it, runs
    /// the refresh on the worker.
    fn execute(&self, item: &Refresh, now_ms: i64) {
        let now = u64::try_from(now_ms).unwrap_or(0);
        if matches!(
            self.service
                .schedule
                .due(&item.name, item.interval_days, now),
            Ok(true)
        ) {
            self.service.refresh_here(&item.name, &item.endpoint);
        }
    }

    /// Nothing is marked, so nothing is cleared: a refused item is listed
    /// again at the next period, still inside its slot.
    fn release(&self, _: &Refresh) {}
}
