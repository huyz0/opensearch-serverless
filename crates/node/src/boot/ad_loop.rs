//! The thread that runs the anomaly detectors this node owns.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};

use super::renew::Renewal;
use crate::ad_route::{Runner, Scheduler, Timing};
use crate::assemble::Assembled;
use crate::job_loop::{Driver, Pool};

/// How often the thread asks the scheduler for work. A tick with nothing due
/// makes no request, so this bounds how late a slot starts and nothing else.
const EVERY: Duration = Duration::from_secs(5);

/// The most time a stop spends writing checkpoints.
const FLUSH_BUDGET: Duration = Duration::from_secs(5);

/// Starts the loop, which runs detectors while anomaly detection is on;
/// `None` when the loop cannot start.
pub(super) fn run_detectors(
    node: &crate::assemble::Config,
    boot: &super::NodeConfig,
    assembled: &Assembled,
    (store, membership, clock): (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    hint: &Arc<crate::meta_hint::Epoch>,
    pool: Option<&Arc<Pool>>,
) -> Option<Renewal> {
    let on = Arc::clone(&node.live.ad);
    let bounds = boot.plugins.ad_bounds;
    let runner = Runner::new(
        store,
        &boot.base,
        Arc::clone(&assembled.search) as _,
        Arc::clone(&assembled.bulk) as _,
        Timing {
            max_skew_ms: bounds.max_skew_ms,
            visibility_lag_ms: bounds.visibility_lag_ms,
        },
    )
    .ok()?
    .with_checkpoints(
        store,
        &boot.base,
        &boot.node_id,
        bounds.checkpoint_interval_ms,
    )
    .ok()?;
    let scheduler = Scheduler::new(
        store,
        &boot.base,
        runner,
        &boot.node_id,
        i64::try_from(boot.plugins.scheduler_refresh_millis).unwrap_or(300_000),
        node.pit_buffer_bytes,
    )
    .ok()?;
    let (members, clock, hint) = (Arc::clone(membership), Arc::clone(clock), Arc::clone(hint));
    let mut seen = 0;
    let scheduler = Arc::new(scheduler);
    let closing = Arc::clone(&scheduler);
    if let Some(pool) = pool {
        // Due detectors run on the shared pool; the stop flushes through the kind's close.
        let driver = Arc::new(
            Driver::new(Arc::clone(&scheduler), Arc::clone(pool))
                .with_optional_tasks(super::loops::run_tasks(assembled)),
        );
        let stop = Arc::clone(&driver);
        return Renewal::spawn_closing(
            "ad-detectors",
            EVERY,
            move || {
                // Off, a pass reads nothing, as on the loop's own thread.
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
            },
            move || stop.close(),
        )
        .ok();
    }
    Renewal::spawn_closing(
        "ad-detectors",
        EVERY,
        move || {
            // Off, a tick reads nothing; the loop picks up where the
            // scheduler left off when the switch comes back on.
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
        },
        // A graceful stop writes the checkpoints of the models fed since
        // their last one, within the time a stop can spare.
        move || {
            let _ = closing.runner().flush(FLUSH_BUDGET);
        },
    )
    .ok()
}
