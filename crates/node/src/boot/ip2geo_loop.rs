//! The thread that lists the datasources due a refresh on the shared job loop.

use std::sync::Arc;
#[cfg(feature = "coordinator")]
use std::time::Duration;

use oss_cluster::lease::{LeaseClock, Membership};

use super::renew::Renewal;
use crate::assemble::Assembled;
use crate::job_loop::Pool;

/// How often the thread asks the kind for work. Between periods the kind makes
/// no request, so this bounds how late a refresh starts and nothing else.
#[cfg(feature = "coordinator")]
const EVERY: Duration = Duration::from_secs(5);

/// Takes the hourly refresh tick over from the service's own ticker and runs it
/// on `pool`; `None` without a pool (the ticker keeps it) or a coordinator.
#[cfg(feature = "coordinator")]
pub(super) fn run_refreshes(
    assembled: &Assembled,
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    pool: Option<&Arc<Pool>>,
) -> Option<Renewal> {
    let pool = pool?;
    let period_ms =
        i64::try_from(crate::ip2geo_route::tick_period().as_millis()).unwrap_or(i64::MAX);
    let kind = Arc::new(crate::ip2geo_route::RefreshKind::adopt(
        &assembled.ip2geo,
        period_ms,
    ));
    let driver = crate::job_loop::Driver::new(kind, Arc::clone(pool))
        .with_optional_tasks(super::loops::run_tasks(assembled));
    let (members, clock) = (Arc::clone(membership), Arc::clone(clock));
    Renewal::spawn_named("ip2geo-refresh-loop", EVERY, move || {
        let live: Vec<String> = members
            .current()
            .iter()
            .map(|lease| lease.node_id.clone())
            .collect();
        let refs: Vec<&str> = live.iter().map(String::as_str).collect();
        let _ = driver.pass(clock.now_millis(), &refs);
    })
    .ok()
}

/// A node without the coordinator role mounts no datasource routes.
#[cfg(not(feature = "coordinator"))]
pub(super) fn run_refreshes(
    _: &Assembled,
    _: (&Arc<Membership>, &Arc<dyn LeaseClock>),
    _: Option<&Arc<Pool>>,
) -> Option<Renewal> {
    None
}
