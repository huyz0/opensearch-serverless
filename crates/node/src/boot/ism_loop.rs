//! The thread that evaluates the managed indices this node owns.

use std::sync::{Arc, OnceLock};

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::actions::threshold::THRESHOLD_ACTION;
use oss_transport::server::Handler;

use super::renew::Renewal;
use crate::assemble::Assembled;

/// Where the threshold handler is set once the scheduler exists.
pub(super) type Slot = Arc<OnceLock<Arc<dyn Handler>>>;

/// Registers `THRESHOLD_ACTION` with an empty slot, set when the runner starts.
pub(super) fn register_threshold(
    registry: &mut crate::handlers::Registry,
) -> Result<Slot, super::BootError> {
    let late = super::transport::Late::default();
    let slot = late.slot();
    registry
        .add(THRESHOLD_ACTION, late)
        .map_err(|e| super::BootError::Cluster(e.to_string()))?;
    Ok(slot)
}

/// Starts the loop; `None` when it cannot start, and always on a node
/// without the coordinator role (its actions need the index services).
#[cfg(not(feature = "coordinator"))]
pub(super) fn run_policies(
    _: &super::NodeConfig,
    _: &crate::assemble::Config,
    _: &Assembled,
    _: (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    _: &Arc<crate::meta_hint::Epoch>,
    (_, _): (Option<&Arc<crate::job_loop::Pool>>, &Slot),
) -> Option<Renewal> {
    None
}

/// Starts the loop; `None` when it cannot start.
#[cfg(feature = "coordinator")]
pub(super) fn run_policies(
    boot: &super::NodeConfig,
    node_config: &crate::assemble::Config,
    assembled: &Assembled,
    (store, membership, clock): (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    hint: &Arc<crate::meta_hint::Epoch>,
    (pool, threshold): (Option<&Arc<crate::job_loop::Pool>>, &Slot),
) -> Option<Renewal> {
    use std::time::Duration;

    // While ISM is off a tick reads nothing.
    let on = Arc::clone(&node_config.live.ism);

    // How often the thread asks the scheduler for work. A tick with nothing due
    // makes no request, so this bounds how late an evaluation starts and
    // nothing else.
    const EVERY: Duration = Duration::from_secs(5);
    // How long the scheduler trusts what it read of the registry and the
    // managed set, so a node pays for the refresh once a minute at most.
    const REFRESH_MS: i64 = 60_000;
    let mut scheduler = crate::ism_run::schedule::Scheduler::new(
        store,
        &boot.base,
        Arc::clone(&assembled.ism_backend) as _,
        &boot.node_id,
        REFRESH_MS,
        node_config.pit_buffer_bytes,
    )
    .ok()?;
    if boot.plugins.ism_history {
        scheduler = scheduler.with_history(Arc::clone(&assembled.bulk) as _);
    }
    let (members, clock, hint) = (Arc::clone(membership), Arc::clone(clock), Arc::clone(hint));
    let mut seen = 0;
    let scheduler = Arc::new(scheduler);
    // A writer that sees a shard's count reach a threshold tells this node,
    // when it owns the index, through this handler.
    if let Ok(descriptors) = oss_meta::DescriptorStore::new(
        Arc::clone(store),
        &boot.base,
        oss_meta::DeleteMode::Conditional,
    ) {
        let counts = crate::ism_counts::RegisterCounts::new(
            Arc::clone(store),
            descriptors,
            &boot.base,
            node_config.pit_buffer_bytes,
        );
        let handler = crate::ism_threshold::ThresholdHandler::new(
            Arc::clone(&scheduler) as Arc<dyn crate::ism_threshold::Waiting>,
            Arc::new(counts),
        );
        threshold.set(Arc::new(handler)).ok();
    }
    if let Some(pool) = pool {
        // Due evaluations run on the shared pool.
        let driver = crate::job_loop::Driver::new(Arc::clone(&scheduler), Arc::clone(pool))
            .with_optional_tasks(super::loops::run_tasks(assembled));
        return Renewal::spawn_named("ism-runner", EVERY, move || {
            if !crate::plugin_gates::PluginGates::on(&on) {
                return;
            }
            let live: Vec<String> = members
                .current()
                .iter()
                .map(|lease| lease.node_id.clone())
                .collect();
            let refs: Vec<&str> = live.iter().map(String::as_str).collect();
            if hint.moved(&mut seen) {
                scheduler.refresh_soon();
            }
            let _ = driver.pass(clock.now_millis(), &refs);
        })
        .ok();
    }
    Renewal::spawn_named("ism-runner", EVERY, move || {
        if !crate::plugin_gates::PluginGates::on(&on) {
            return;
        }
        let live: Vec<String> = members
            .current()
            .iter()
            .map(|lease| lease.node_id.clone())
            .collect();
        let refs: Vec<&str> = live.iter().map(String::as_str).collect();
        // A failed tick is tried again at the next one.
        if hint.moved(&mut seen) {
            scheduler.refresh_soon();
        }
        let _ = scheduler.tick(clock.now_millis(), &refs);
    })
    .ok()
}
