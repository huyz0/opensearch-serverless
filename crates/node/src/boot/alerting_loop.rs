//! The thread that runs the alerting monitors this node tries.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};

use super::renew::Renewal;
use crate::ad_route::Timing;
use crate::alerting_route::AlertingService;
use crate::alerting_run::Scheduler;
use crate::assemble::Assembled;
use crate::job_loop::{Driver, Pool};

/// How often the thread asks the scheduler for work. A tick with nothing due
/// makes no request, so this bounds how late a slot starts and nothing else.
const EVERY: Duration = Duration::from_secs(5);

/// The room to read one index descriptor into.
const DESCRIPTOR_BUFFER: usize = 1 << 16;

/// The placement and claimer count the cluster settings give the scheduler.
fn policy(plugins: &crate::boot::config::plugins::Switches) -> (Option<bool>, usize) {
    (
        plugins.job_placement.by_shard(),
        usize::try_from(plugins.job_claimers).unwrap_or(2),
    )
}

/// Starts the loop; `None` when it cannot start.
pub(super) fn run_monitors(
    (boot, registers): (&super::NodeConfig, &crate::meta_registers::MetaRegisters),
    assembled: &Assembled,
    (store, membership, clock): (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    hint: &Arc<crate::meta_hint::Epoch>,
    pool: Option<&Arc<Pool>>,
) -> Option<Renewal> {
    let descriptors = registers
        .descriptors(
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
        .with_history(Arc::clone(&assembled.bulk) as _)
        .with_cluster_health(Arc::clone(&assembled.cluster_health));
    if let Some(notifier) = &assembled.notifier {
        service = service.with_sender(Arc::clone(notifier) as _);
    }
    let policy = policy(&boot.plugins);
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
    .with_backup_grace(i64::try_from(boot.plugins.alerting_backup_grace_millis).unwrap_or(10_000))
    .with_policy(policy.0, policy.1);
    let (members, clock, hint) = (Arc::clone(membership), Arc::clone(clock), Arc::clone(hint));
    let mut seen = 0;
    let live_nodes = move || -> Vec<String> {
        members
            .current()
            .iter()
            .map(|lease| lease.node_id.clone())
            .collect()
    };
    if let Some(pool) = pool {
        // Due monitors run on the shared pool, a tenant at a time up to its cap.
        let scheduler = Arc::new(scheduler);
        let driver = Arc::new(
            Driver::new(Arc::clone(&scheduler), Arc::clone(pool))
                .with_optional_tasks(super::loops::run_tasks(assembled)),
        );
        let stop = Arc::clone(&driver);
        return Renewal::spawn_closing(
            "alerting-monitors",
            EVERY,
            move || {
                let live = live_nodes();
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

#[cfg(test)]
mod tests {
    use super::policy;
    use crate::boot::config::plugins::{JobPlacement, Switches};

    #[test]
    fn the_scheduler_gets_the_placement_and_claimers_the_settings_name() {
        let with = |job_placement, job_claimers| Switches {
            job_placement,
            job_claimers,
            ..Switches::default()
        };
        assert_eq!(policy(&with(JobPlacement::Shard, 3)), (Some(true), 3));
        assert_eq!(policy(&with(JobPlacement::Tenant, 1)), (Some(false), 1));
        assert_eq!(policy(&with(JobPlacement::Manifest, 4)), (None, 4));
    }
}
