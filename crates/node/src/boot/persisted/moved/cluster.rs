//! The moved cluster timing, job, registry and tombstone knobs.

use oss_types::settings::Setting;

/// Each moved environment variable of this group and its setting.
pub(super) fn moved() -> Vec<(&'static str, &'static Setting)> {
    // ALLOC: one entry a moved knob, at start.
    vec![
        (
            "OSS_CLUSTER_SETTINGS_POLL_MS",
            crate::settings::lifecycle::SETTINGS_POLL_MILLIS.setting(),
        ),
        (
            "OSS_META_PROBE_MS",
            crate::settings::lifecycle::META_PROBE_MILLIS.setting(),
        ),
        (
            "OSS_RETIRE_TIMEOUT_MS",
            crate::settings::lifecycle::RETIRE_TIMEOUT_MILLIS.setting(),
        ),
        (
            "OSS_DEAD_LEASE_BACKOFF",
            crate::settings::lifecycle::DEAD_LEASE_BACKOFF.setting(),
        ),
        (
            "OSS_JOBS_WORKERS",
            crate::settings::lifecycle::JOBS_WORKERS.setting(),
        ),
        (
            "OSS_JOBS_PER_TENANT",
            crate::settings::lifecycle::JOBS_PER_TENANT.setting(),
        ),
        (
            "OSS_JOBS_QUEUE",
            crate::settings::lifecycle::JOBS_QUEUE.setting(),
        ),
        (
            "OSS_SCHEDULER_REFRESH_MS",
            crate::settings::lifecycle::SCHEDULER_REFRESH_MILLIS.setting(),
        ),
        (
            "OSS_REGISTRY_REVS",
            crate::settings::lifecycle::REGISTRY_REVISIONS.setting(),
        ),
        (
            "OSS_REGISTRY_ACTIVE_SHARDS",
            crate::settings::lifecycle::REGISTRY_ACTIVE_SHARDS.setting(),
        ),
        (
            "OSS_RESIDENT_PAGE_BYTES",
            crate::settings::lifecycle::RESIDENT_PAGE_BYTES.setting(),
        ),
        (
            "OSS_TOMBSTONE_SWEEP_MS",
            crate::settings::lifecycle::TOMBSTONE_SWEEP_MILLIS.setting(),
        ),
        (
            "OSS_LEASE_REFRESH_MS",
            crate::settings::lifecycle::LEASE_REFRESH_MILLIS.setting(),
        ),
        (
            "OSS_DRAIN_SETTLE_MS",
            crate::settings::lifecycle::DRAIN_SETTLE_MILLIS.setting(),
        ),
        (
            "OSS_PLUGIN_HINT_GAP_MS",
            crate::settings::lifecycle::PLUGIN_HINT_GAP_MILLIS.setting(),
        ),
        ("OSS_COMMIT_PUSH", crate::commit_push::ENABLED.setting()),
    ]
}
