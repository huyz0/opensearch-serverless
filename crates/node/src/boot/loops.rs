//! The plugin loops that run on a schedule, started together.

mod plugin_jobs;

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};

use super::NodeConfig;
use super::ad_loop::run_detectors;
use super::alerting_loop::run_monitors;
use super::ip2geo_loop::run_refreshes;
use super::ism_loop::{Slot, run_policies};
use super::renew::Renewal;
use crate::assemble::Assembled;
use crate::assemble::Config;
use crate::job_loop::Pool;
use crate::meta_hint::Epoch;
use plugin_jobs::run_plugin_jobs;

/// Starts the anomaly detection, alerting, ISM and datasource refresh loops; each is `None` when
/// its plugin is off. Each refreshes early when `hint` says a peer changed
/// what it reads.
pub(super) fn start(
    (node, boot, assembled): (&Config, &NodeConfig, &Assembled),
    shared: (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    hint: &Arc<Epoch>,
    threshold: &Slot,
) -> Vec<Renewal> {
    // One pool for every kind that runs due work, so the tenant cap and the queue bound hold across them.
    let pool = boot.plugins.jobs.then(|| {
        Arc::new(Pool::new(
            usize::try_from(boot.plugins.job_workers).unwrap_or(8),
            usize::try_from(boot.plugins.job_per_tenant).unwrap_or(2),
            usize::try_from(boot.plugins.job_queue).unwrap_or(64),
        ))
    });
    [
        run_detectors(node, boot, assembled, shared, hint, pool.as_ref()),
        run_monitors(
            (boot, &node.registers),
            assembled,
            shared,
            hint,
            pool.as_ref(),
        ),
        run_policies(
            boot,
            node,
            assembled,
            shared,
            hint,
            (pool.as_ref(), threshold),
        ),
        run_refreshes(assembled, (shared.1, shared.2), pool.as_ref()),
    ]
    .into_iter()
    .flatten()
    .chain(run_plugin_jobs(
        (assembled, &node.node_id),
        (boot.plugins.job_placement, boot.plugins.job_claimers),
        (shared.1, shared.2),
        pool.as_ref(),
    ))
    .collect()
}

/// Where the nodes' scheduled runs register as tasks; none on a node without
/// the coordinator role, which holds no task registry.
#[cfg(feature = "coordinator")]
pub(super) fn run_tasks(assembled: &Assembled) -> Option<Arc<dyn crate::job_loop::RunTasks>> {
    Some(Arc::new(Arc::clone(&assembled.tasks)))
}

/// A node without the coordinator role registers no scheduled runs.
#[cfg(not(feature = "coordinator"))]
pub(super) fn run_tasks(_: &Assembled) -> Option<Arc<dyn crate::job_loop::RunTasks>> {
    None
}
