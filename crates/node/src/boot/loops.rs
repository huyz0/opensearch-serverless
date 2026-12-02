//! The plugin loops that run on a schedule, started together.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};

use super::NodeConfig;
use super::ad_loop::run_detectors;
use super::alerting_loop::run_monitors;
use super::ism_loop::run_policies;
use super::renew::Renewal;
use crate::assemble::Assembled;
use crate::assemble::Config;
use crate::job_loop::Pool;
use crate::meta_hint::Epoch;

type Loop = Option<Renewal>;

/// Starts the anomaly detection, alerting and ISM loops; each is `None` when
/// its plugin is off. Each refreshes early when `hint` says a peer changed
/// what it reads.
pub(super) fn start(
    (node, boot, assembled): (&Config, &NodeConfig, &Assembled),
    shared: (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    hint: &Arc<Epoch>,
) -> (Loop, Loop, Loop) {
    // One pool for every kind that runs due work, so the tenant cap and the queue bound hold across them.
    let pool = boot.plugins.jobs.then(|| {
        Arc::new(Pool::new(
            usize::try_from(boot.plugins.job_workers).unwrap_or(8),
            usize::try_from(boot.plugins.job_per_tenant).unwrap_or(2),
            usize::try_from(boot.plugins.job_queue).unwrap_or(64),
        ))
    });
    (
        run_detectors(node, boot, assembled, shared, hint, pool.as_ref()),
        run_monitors(boot, assembled, shared, hint, pool.as_ref()),
        run_policies(boot, node, assembled, shared, hint, pool.as_ref()),
    )
}
