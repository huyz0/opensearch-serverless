//! The threads that list the jobs plugins registered, one for each kind a
//! ready plugin declared, on the shared job loop.

use std::sync::Arc;
#[cfg(feature = "coordinator")]
use std::time::Duration;

use oss_cluster::lease::{LeaseClock, Membership};

use super::super::config::plugins::JobPlacement;
use super::super::renew::Renewal;
use crate::assemble::Assembled;
use crate::job_loop::Pool;

/// How often a thread asks its kind for work. The kind lists at half its
/// shortest period and makes no request between, so this bounds how late a
/// listing starts and nothing else.
#[cfg(feature = "coordinator")]
const EVERY: Duration = Duration::from_secs(5);

/// Starts a loop for every kind a ready plugin declared; none without a pool.
#[cfg(feature = "coordinator")]
pub(super) fn run_plugin_jobs(
    (assembled, node): (&Assembled, &str),
    placement: (JobPlacement, u64),
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    pool: Option<&Arc<Pool>>,
) -> Vec<Renewal> {
    let Some(pool) = pool else {
        return Vec::new();
    };
    let by_shard = match placement.0 {
        JobPlacement::Manifest => None,
        JobPlacement::Tenant => Some(false),
        JobPlacement::Shard => Some(true),
    };
    let claimers = usize::try_from(placement.1).unwrap_or(2);
    let mut out = Vec::new();
    for (plugin, schedule) in assembled.schedules.kinds() {
        let Some(store) = assembled.schedules.store(plugin.id(), schedule.kind()) else {
            continue;
        };
        let name = format!("plugin-jobs-{}-{}", plugin.id(), schedule.kind());
        let kind = Arc::new(
            crate::plugins::PluginJobKind::new(
                plugin,
                schedule.kind(),
                store,
                (schedule.min_interval_s(), schedule.discovery()),
                node,
                crate::clock::now_millis,
            )
            .with_policy(by_shard, claimers),
        );
        let driver = crate::job_loop::Driver::new(kind, Arc::clone(pool))
            .with_optional_tasks(super::run_tasks(assembled));
        let (members, clock) = (Arc::clone(membership), Arc::clone(clock));
        let spawned = Renewal::spawn_named(&name, EVERY, move || {
            let live: Vec<String> = members
                .current()
                .iter()
                .map(|lease| lease.node_id.clone())
                .collect();
            let refs: Vec<&str> = live.iter().map(String::as_str).collect();
            let _ = driver.pass(clock.now_millis(), &refs);
        });
        if let Ok(renewal) = spawned {
            out.push(renewal);
        }
    }
    out
}

/// A node without the coordinator role runs no plugin jobs.
#[cfg(not(feature = "coordinator"))]
pub(super) fn run_plugin_jobs(
    _: (&Assembled, &str),
    _: (JobPlacement, u64),
    _: (&Arc<Membership>, &Arc<dyn LeaseClock>),
    _: Option<&Arc<Pool>>,
) -> Vec<Renewal> {
    Vec::new()
}
