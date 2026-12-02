//! The thread that runs the alerting monitors this node tries.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};

use super::renew::Renewal;
use crate::ad_route::Timing;
use crate::alerting_route::AlertingService;
use crate::alerting_run::Scheduler;
use crate::assemble::Assembled;
use crate::job_loop::JobLoop;

/// How often the thread asks the scheduler for work. A tick with nothing due
/// makes no request, so this bounds how late a slot starts and nothing else.
const EVERY: Duration = Duration::from_secs(5);

/// The room to read one index descriptor into.
const DESCRIPTOR_BUFFER: usize = 1 << 16;

/// Starts the loop; `None` when it cannot start.
pub(super) fn run_monitors(
    boot: &super::NodeConfig,
    assembled: &Assembled,
    (store, membership, clock): (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    hint: &Arc<crate::meta_hint::Epoch>,
) -> Option<Renewal> {
    let descriptors = oss_meta::DescriptorStore::new(
        Arc::clone(store),
        &boot.base,
        oss_meta::DeleteMode::Tombstone,
    )
    .ok()?;
    let mut service = AlertingService::new(store, &boot.base)
        .with_descriptors(descriptors, DESCRIPTOR_BUFFER)
        .with_search(Arc::clone(&assembled.search) as _)
        .with_matches(Arc::new(crate::shard_matches::SearchMatches::new(
            Arc::clone(&assembled.search),
        )))
        .with_history(Arc::clone(&assembled.bulk) as _);
    if let Some(notifier) = &assembled.notifier {
        service = service.with_sender(Arc::clone(notifier) as _);
    }
    let scheduler = Scheduler::new(
        store,
        &boot.base,
        service,
        &boot.node_id,
        i64::try_from(boot.plugins.scheduler_refresh_millis).unwrap_or(300_000),
        Timing {
            max_skew_ms: 5_000,
            visibility_lag_ms: 5_000,
        },
    )
    .ok()?
    .with_backup_grace(i64::try_from(boot.plugins.alerting_backup_grace_millis).unwrap_or(10_000));
    let (members, clock, hint) = (Arc::clone(membership), Arc::clone(clock), Arc::clone(hint));
    let mut seen = 0;
    let live_nodes = move || -> Vec<String> {
        members
            .current()
            .iter()
            .map(|lease| lease.node_id.clone())
            .collect()
    };
    if boot.plugins.jobs {
        // Due monitors run on the shared pool, a tenant at a time up to its cap.
        let scheduler = Arc::new(scheduler);
        let mut jobs = JobLoop::new(
            usize::try_from(boot.plugins.job_workers).unwrap_or(8),
            usize::try_from(boot.plugins.job_per_tenant).unwrap_or(2),
            usize::try_from(boot.plugins.job_queue).unwrap_or(64),
        );
        jobs.register(Arc::clone(&scheduler));
        // The pass and the stop share the loop; both run on the renewal's thread.
        let jobs = Arc::new(Mutex::new(Some(jobs)));
        let stop = Arc::clone(&jobs);
        return Renewal::spawn_closing(
            "alerting-monitors",
            EVERY,
            move || {
                let live = live_nodes();
                let refs: Vec<&str> = live.iter().map(String::as_str).collect();
                if hint.moved(&mut seen) {
                    scheduler.refresh_soon();
                }
                if let Some(jobs) = jobs.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    let _ = jobs.pass(clock.now_millis(), &refs);
                }
            },
            move || {
                let jobs = stop.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(jobs) = jobs {
                    jobs.stop();
                }
            },
        )
        .ok();
    }
    Renewal::spawn_named("alerting-monitors", EVERY, move || {
        let live = live_nodes();
        let refs: Vec<&str> = live.iter().map(String::as_str).collect();
        // A failed tick is tried again at the next one.
        if hint.moved(&mut seen) {
            scheduler.refresh_soon();
        }
        let _ = scheduler.tick(clock.now_millis(), &refs);
    })
    .ok()
}
