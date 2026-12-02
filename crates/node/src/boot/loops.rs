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
    (
        run_detectors(node, boot, assembled, shared, hint),
        run_monitors(boot, assembled, shared, hint),
        run_policies(boot, node, assembled, shared, hint),
    )
}
