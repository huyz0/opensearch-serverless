//! The switches and timings of the plugins ported natively, read from the environment.

mod ad;
mod native;

pub use ad::Bounds as AdBounds;

/// Which plugin routes this node serves; ISM, AD, ML, observability and reports are on by default, `OSS_*=false` turns one off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    /// `serverless.ism.enabled` (`OSS_ISM`): the index state management policy routes.
    pub ism: bool,
    /// `serverless.ism.history.enabled` (`OSS_ISM_HISTORY`): the runner leaves a document in the history index for each step that changes a record. Off by default until the cost of those writes is measured.
    pub ism_history: bool,
    /// `serverless.ad.enabled` (`OSS_AD`): the anomaly detection detector routes.
    pub ad: bool,
    /// The anomaly detection checkpoint interval, clock skew and visibility lag.
    pub ad_bounds: AdBounds,
    /// `OSS_SCHEDULER_REFRESH_MS`: how long alerting and AD trust a read of their registries.
    pub scheduler_refresh_millis: u64,
    /// `OSS_ALERTING_BACKUP_GRACE_MS`: how long a monitor's second claimer waits, then reads before it writes; 0 swaps at once.
    pub alerting_backup_grace_millis: u64,
    /// `serverless.jobs.enabled` (`OSS_JOBS`): alerting runs its due monitors on the shared job pool; false keeps its own serial loop.
    pub jobs: bool,
    /// `OSS_JOBS_WORKERS`: the worker threads of the job pool.
    pub job_workers: u64,
    /// `OSS_JOBS_PER_TENANT`: the most items of one tenant that run at once.
    pub job_per_tenant: u64,
    /// `OSS_JOBS_QUEUE`: the most due items waiting; a further one is skipped and counted.
    pub job_queue: u64,
    /// `serverless.jobs.placement`: how plugin job kinds are listed across nodes.
    pub job_placement: JobPlacement,
    /// `serverless.jobs.claimers`: the nodes that list each registry shard in shard placement, 1 to 4.
    pub job_claimers: u64,
    /// `serverless.tasks.wait.max` (`OSS_TASKS_WAIT_MAX_SECS`): the longest `GET /_tasks/{id}?wait_for_completion=true` may wait, in seconds.
    pub tasks_wait_max_secs: u64,
    /// `serverless.tasks.per_owner.max` (`OSS_TASKS_PER_OWNER_MAX`): the most by-query tasks one user may have running on a node, 1 to 32.
    pub tasks_per_owner_max: u64,
    /// `OSS_REGISTRY_REVS`: registries keep a change counter a tenant, bumped before its shard moves, so a scheduler re-reads only tenants that changed. Off: a change costs two requests more and a refresh reads every tenant.
    pub registry_revs: bool,
    /// `OSS_REGISTRY_ACTIVE_SHARDS`: registries keep a bitmap of the shards that hold a tenant.
    pub registry_active_shards: bool,
    /// `serverless.ml.enabled` (`OSS_ML`): the ML Commons registry routes.
    pub ml: bool,
    /// `serverless.async_search.enabled` (`OSS_ASYNC_SEARCH`): the asynchronous search routes.
    pub async_search: bool,
    /// `serverless.observability.enabled` (`OSS_OBSERVABILITY`): the observability object routes.
    pub observability: bool,
    /// `serverless.reports.enabled` (`OSS_REPORTS`): the report definition routes.
    pub reports: bool,
    /// `serverless.plugins.grpc.enabled` (`OSS_PLUGINS_GRPC`): load the gRPC plugins the policy names.
    pub grpc: bool,
    /// `serverless.plugins.native.enabled` (`OSS_PLUGINS_NATIVE`): load the native libraries the policy names.
    pub native: bool,
    /// `serverless.plugins.native.stuck_action` and `max_stuck`: what a native call past its deadline leads to.
    pub native_stuck: crate::plugins::NativeStuck,
}

/// Whether the cluster overrides what each plugin job kind declared for how its jobs are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JobPlacement {
    /// Each kind's own discovery.
    #[default]
    Manifest,
    /// Every node lists every tenant.
    Tenant,
    /// A node lists the registry shards it claims.
    Shard,
}

impl JobPlacement {
    /// What the setting overrides a kind's declared discovery with: `Some(true)` lists by shard, `Some(false)` lists every tenant, `None` keeps the declaration.
    #[must_use]
    pub fn by_shard(self) -> Option<bool> {
        match self {
            Self::Manifest => None,
            Self::Tenant => Some(false),
            Self::Shard => Some(true),
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "manifest" => Ok(Self::Manifest),
            "tenant" => Ok(Self::Tenant),
            "shard" => Ok(Self::Shard),
            other => Err(format!(
                "OSS_JOBS_PLACEMENT [{other}] is not manifest, tenant or shard"
            )),
        }
    }
}

/// Reads each switch.
pub(super) fn read(
    flag: &impl Fn(&str, &str) -> Result<bool, String>,
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
    or: &impl Fn(&str, &str) -> String,
) -> Result<Switches, String> {
    Ok(Switches {
        ism: flag("OSS_ISM", "true")?,
        ism_history: flag("OSS_ISM_HISTORY", "false")?,
        ad: flag("OSS_AD", "true")?,
        ad_bounds: ad::read(bounded)?,
        scheduler_refresh_millis: bounded("OSS_SCHEDULER_REFRESH_MS", "300000", 1_000, 3_600_000)?,
        alerting_backup_grace_millis: bounded("OSS_ALERTING_BACKUP_GRACE_MS", "10000", 0, 600_000)?,
        jobs: flag("OSS_JOBS", "true")?,
        job_workers: bounded("OSS_JOBS_WORKERS", "8", 1, 256)?,
        job_per_tenant: bounded("OSS_JOBS_PER_TENANT", "2", 1, 64)?,
        job_queue: bounded("OSS_JOBS_QUEUE", "64", 1, 100_000)?,
        job_placement: JobPlacement::parse(&or(
            "OSS_JOBS_PLACEMENT",
            crate::jobs_setting::JOBS_PLACEMENT.default(),
        ))?,
        job_claimers: bounded("OSS_JOBS_CLAIMERS", "2", 1, 4)?,
        tasks_wait_max_secs: bounded("OSS_TASKS_WAIT_MAX_SECS", "300", 1, 86_400)?,
        tasks_per_owner_max: bounded("OSS_TASKS_PER_OWNER_MAX", "8", 1, 32)?,
        registry_revs: flag("OSS_REGISTRY_REVS", "false")?,
        registry_active_shards: flag("OSS_REGISTRY_ACTIVE_SHARDS", "true")?,
        ml: flag("OSS_ML", "true")?,
        async_search: flag("OSS_ASYNC_SEARCH", "true")?,
        observability: flag("OSS_OBSERVABILITY", "true")?,
        reports: flag("OSS_REPORTS", "true")?,
        grpc: flag("OSS_PLUGINS_GRPC", "true")?,
        native: flag("OSS_PLUGINS_NATIVE", "true")?,
        native_stuck: native::read(or)?,
    })
}

impl Switches {
    /// Sets what registries made from now on keep: the active-shard bitmap and
    /// the per-tenant change counters, and the task limits.
    pub fn apply_registry_defaults(&self) {
        oss_meta::set_active_shards_default(self.registry_active_shards);
        oss_meta::set_revs_default(self.registry_revs);
        #[cfg(feature = "coordinator")]
        crate::by_query::tune(self.tasks_wait_max_secs, self.tasks_per_owner_max);
    }
}
