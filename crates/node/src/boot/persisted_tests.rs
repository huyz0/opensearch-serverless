use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use oss_blob::{BlobStore, FsStore};
use oss_meta::ClusterConfig;
use oss_types::settings::Source;

use super::{moved, node_config, over, warnings};
use crate::boot::config::NodeConfig;

struct Held(BTreeMap<&'static str, &'static str>);

impl Source for Held {
    fn value(&self, key: &str) -> Option<&str> {
        self.0.get(key).copied()
    }
}

fn held(pairs: &[(&'static str, &'static str)]) -> Held {
    Held(pairs.iter().copied().collect())
}

fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |key| {
        [
            ("OSS_NODE_ID", "n1"),
            ("OSS_STORE", "fs"),
            ("OSS_FS_ROOT", "/data"),
        ]
        .iter()
        .chain(pairs)
        .rev()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn a_moved_variable_in_the_environment_is_ignored_and_named() {
    let pairs = [("OSS_SQL", "false")];
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert!(c.sql, "the default, not the environment's false");
    let warned = warnings(&env(&pairs), &none);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("OSS_SQL"), "{}", warned[0]);
    assert!(
        warned[0].contains("serverless.sql.enabled"),
        "{}",
        warned[0]
    );
}

#[test]
fn the_register_sets_a_moved_knob_whatever_the_environment_says() {
    let pairs = [("OSS_SQL", "true")];
    let held = held(&[
        ("serverless.sql.enabled", "false"),
        ("serverless.ism.enabled", "false"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert!(!c.sql);
    assert!(!c.plugins.ism);
    assert!(c.plugins.ad, "an unset key takes its default");
}

#[test]
fn a_value_the_setting_refuses_takes_the_default_and_is_named() {
    let held = held(&[("serverless.ml.enabled", "maybe")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &held)).expect("valid");
    assert!(c.plugins.ml);
    let warned = warnings(&env(&[]), &held);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("serverless.ml.enabled"), "{}", warned[0]);
}

#[test]
fn what_did_not_move_is_still_read_from_the_environment() {
    let pairs = [("OSS_NODE_ID", "n7"), ("OSS_SCHEDULER_REFRESH_MS", "2000")];
    let c = NodeConfig::from_lookup(over(env(&pairs), &held(&[]))).expect("valid");
    assert_eq!(c.node_id, "n7");
    assert_eq!(c.plugins.scheduler_refresh_millis, 2_000);
}

#[test]
fn each_moved_knob_is_registered_and_its_default_is_the_environments() {
    let registry = crate::settings::registry().expect("registry");
    for (var, setting) in moved() {
        assert!(
            registry.get(setting.key).is_some(),
            "{var}: {} unregistered",
            setting.key
        );
    }
    let from_env = NodeConfig::from_lookup(env(&[])).expect("valid");
    let from_defaults = NodeConfig::from_lookup(over(env(&[]), &held(&[]))).expect("valid");
    assert_eq!(
        from_env, from_defaults,
        "a moved knob's default changed when it moved"
    );
}

#[test]
fn the_register_sets_the_security_knobs_and_the_environment_cannot() {
    let pairs = [
        ("OSS_SECURITY_REFRESH_MS", "2000"),
        ("OSS_SECURITY_AUDIT_QUEUE", "7"),
    ];
    let held = held(&[
        ("serverless.security.refresh_millis", "5000"),
        ("serverless.security.audit.queue_size", "64"),
        (
            "serverless.security.audit.categories",
            "FAILED_LOGIN,BAD_HEADERS",
        ),
        ("serverless.security.authn.anonymous", "true"),
        ("serverless.security.authn.proxy.user_header", "x-user"),
        ("serverless.security.authn.proxy.subjects", "proxy.example"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.security_refresh_millis, 5000);
    assert_eq!(c.security_audit.queue, 64);
    assert_eq!(c.security_audit.names(), ["FAILED_LOGIN", "BAD_HEADERS"]);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.security.refresh_millis")),
        "{warned:?}"
    );
}

#[test]
fn a_secret_or_a_node_local_path_stays_in_the_environment() {
    let kept = [
        "OSS_SECURITY_ADMIN_HASH",
        "OSS_SECURITY_JWT_KEY",
        "OSS_SECURITY_PROXY_SECRET",
        "OSS_SECURITY_LDAP_BIND_PASSWORD",
        "OSS_SECURITY_LDAP_CA_FILE",
        "OSS_SECURITY_AUDIT_FILE",
    ];
    let names: Vec<_> = moved().into_iter().map(|(var, _)| var).collect();
    for var in kept {
        assert!(!names.contains(&var), "{var} is a secret or a path");
    }
}

#[test]
fn a_security_knob_is_written_by_the_security_administrator_only() {
    for (var, setting) in crate::security_setting::knobs::moved() {
        assert!(
            crate::security_runtime::admin_only_setting(setting.key),
            "{var}: {} is open to any cluster settings writer",
            setting.key
        );
    }
    assert!(!crate::security_runtime::admin_only_setting(
        "serverless.security.enabled"
    ));
}

#[test]
fn a_refusal_names_the_setting_not_the_variable() {
    let held = held(&[
        ("serverless.security.authn.ldap.url", "ldaps://dir.example"),
        ("serverless.security.authn.oidc.audience_any", "false"),
    ]);
    let e = NodeConfig::from_lookup(over(env(&[]), &held)).expect_err("a user base is required");
    let named = crate::security_setting::knobs::name_settings(&e);
    assert!(
        named.contains("[serverless.security.authn.ldap.user_base]"),
        "{named}"
    );
    assert!(!named.contains("OSS_SECURITY_LDAP_USER_BASE"), "{named}");
}

#[test]
fn a_write_that_would_stop_every_node_is_refused() {
    use crate::security_setting::knobs::{check_merged, stale_jwt_rules};
    let ok = held(&[("serverless.security.audit.categories", "NONE")]);
    assert!(check_merged(&ok).is_ok());
    for (key, value) in [
        ("serverless.security.authn.ldap.url", "ldaps://dir.example"),
        ("serverless.security.authn.jwt.require_exp", "maybe"),
        ("serverless.security.audit.categories", "NOPE"),
        ("serverless.security.authn.anonymous", "true\u{0}"),
    ] {
        let bad = held(&[(key, value)]);
        let e = check_merged(&bad);
        assert!(
            key == "serverless.security.authn.anonymous" || e.is_err(),
            "{key}"
        );
    }
    let e = check_merged(&held(&[(
        "serverless.security.authn.ldap.url",
        "ldaps://d.example",
    )]))
    .expect_err("a user base is required");
    assert!(
        e.contains("serverless.security.authn.ldap.user_base"),
        "{e}"
    );
    let pairs = [
        ("OSS_SECURITY_JWT_KEY", "k"),
        ("OSS_SECURITY_JWT_ISSUER", "me"),
    ];
    let stale = stale_jwt_rules(&env(&pairs)).expect("refused");
    assert!(
        stale.contains("serverless.security.authn.jwt.issuer"),
        "{stale}"
    );
    assert!(stale_jwt_rules(&env(&[("OSS_SECURITY_JWT_ISSUER", "me")])).is_none());
}

fn root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oss-persisted-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

#[test]
fn a_node_reads_the_register_once_at_start() {
    let dir = root("read");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&dir).expect("store"));
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    ClusterConfig::new(store, "")
        .expect("config")
        .update(&[("serverless.reports.enabled", Some("false"))], &mut buf)
        .expect("update");
    let path = dir.to_string_lossy().into_owned();
    let pairs = [("OSS_FS_ROOT", path.as_str()), ("OSS_REPORTS", "true")];
    let (c, warned) = node_config(env(&pairs)).expect("config");
    assert!(!c.plugins.reports);
    assert_eq!(warned.len(), 1, "{warned:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_node_with_no_register_takes_the_defaults() {
    let dir = root("absent");
    let path = dir.to_string_lossy().into_owned();
    let (c, warned) = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect("config");
    assert!(c.plugins.reports);
    assert!(warned.is_empty(), "{warned:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_register_that_cannot_be_read_stops_the_start() {
    let dir = root("bad");
    let store = FsStore::new(&dir).expect("store");
    store
        .create_register(
            &oss_format::cluster_config_key("").expect("key"),
            b"{not json",
        )
        .expect("create");
    let path = dir.to_string_lossy().into_owned();
    let why = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect_err("refused");
    assert!(why.starts_with("cluster settings:"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_environments_refusal_stops_the_start() {
    let why = node_config(env(&[("OSS_BASE", "prod")])).expect_err("refused");
    assert!(why.contains("OSS_BASE"), "{why}");
}

#[test]
fn the_lease_lifetime_is_read_from_the_register_at_start() {
    let pairs = [("OSS_LEASE_TTL_MS", "30000")];
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert_eq!(
        c.lease_ttl_millis, 60_000,
        "the default, not the environment's"
    );
    let set = held(&[("serverless.lease.ttl_millis", "45000")]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &set)).expect("valid");
    assert_eq!(c.lease_ttl_millis, 45_000);
    assert_eq!(c.renew_every(), std::time::Duration::from_secs(15));
}

#[test]
fn a_lease_lifetime_under_three_seconds_is_refused_from_the_register() {
    let at = held(&[("serverless.lease.ttl_millis", "3000")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &at)).expect("valid");
    assert_eq!(c.lease_ttl_millis, 3_000, "the floor is taken");
    let under = held(&[("serverless.lease.ttl_millis", "2999")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &under)).expect("valid");
    assert_eq!(c.lease_ttl_millis, 60_000, "below it, the default");
    let named = warnings(&env(&[]), &under);
    assert!(
        named
            .iter()
            .any(|w| w.contains("serverless.lease.ttl_millis")),
        "{named:?}"
    );
}

#[test]
fn the_job_placement_and_claimers_come_from_the_register_and_default_to_the_manifest_and_two() {
    use crate::boot::config::plugins::JobPlacement;
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&[]), &none)).expect("valid");
    assert_eq!(c.plugins.job_placement, JobPlacement::Manifest);
    assert_eq!(c.plugins.job_claimers, 2);
    let set = held(&[
        ("serverless.jobs.placement", "shard"),
        ("serverless.jobs.claimers", "1"),
    ]);
    let pairs = [("OSS_JOBS_PLACEMENT", "tenant")];
    let c = NodeConfig::from_lookup(over(env(&pairs), &set)).expect("valid");
    assert_eq!(c.plugins.job_placement, JobPlacement::Shard);
    assert_eq!(c.plugins.job_claimers, 1);
    assert_eq!(JobPlacement::Manifest.by_shard(), None);
    assert_eq!(JobPlacement::Tenant.by_shard(), Some(false));
    assert_eq!(JobPlacement::Shard.by_shard(), Some(true));
    // A count outside 1 to 4 takes the default.
    for text in ["0", "9"] {
        let out = [("serverless.jobs.claimers", text)];
        let c = NodeConfig::from_lookup(over(env(&[]), &held(&out))).expect("valid");
        assert_eq!(c.plugins.job_claimers, 2, "{text}");
    }
    // A value the setting refuses takes the default.
    let bad = held(&[("serverless.jobs.placement", "everywhere")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &bad)).expect("valid");
    assert_eq!(c.plugins.job_placement, JobPlacement::Manifest);
}

// docs/specs/dynamic-commit-and-painless-limits AC-2 and AC-7
#[test]
fn the_commit_switches_are_read_from_the_register_and_their_variables_ignored() {
    let pairs = [
        ("OSS_COMMIT_STAGING", "false"),
        ("OSS_COMMIT_LOGGED", "false"),
        ("OSS_COMMIT_OPEN_FROM_LOGGED", "false"),
        ("OSS_COMMIT_CHECKPOINT_MS", "5000"),
    ];
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert_eq!(c.commit_checkpoint_millis, Some(60_000), "the defaults");
    assert!(c.commit_logged.writes() && c.commit_logged.opens());
    let warned = warnings(&env(&pairs), &none);
    assert_eq!(warned.len(), 4, "{warned:?}");
    for key in [
        "serverless.wal.node_log.commits.staging",
        "serverless.wal.node_log.commits.logged",
        "serverless.wal.node_log.commits.open_from_logged",
        "serverless.wal.node_log.commits.checkpoint_millis",
    ] {
        assert!(warned.iter().any(|w| w.contains(key)), "{key}: {warned:?}");
    }
    let opened_off = held(&[("serverless.wal.node_log.commits.open_from_logged", "false")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &opened_off)).expect("valid");
    assert!(c.commit_logged.writes() && !c.commit_logged.opens());
    assert_eq!(warnings(&env(&[]), &opened_off), Vec::<String>::new());
    let staging_off = held(&[("serverless.wal.node_log.commits.staging", "false")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &staging_off)).expect("valid");
    assert_eq!(c.commit_checkpoint_millis, None);
    assert!(!c.commit_logged.writes(), "logging needs staging");
    let derived = warnings(&env(&[]), &staging_off);
    assert_eq!(derived.len(), 2, "both named as off: {derived:?}");
    assert!(derived[0].contains("commits.logged"), "{derived:?}");
    assert!(
        derived[1].contains("commits.open_from_logged"),
        "{derived:?}"
    );
    let logged_off = held(&[("serverless.wal.node_log.commits.logged", "false")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &logged_off)).expect("valid");
    assert_eq!(c.commit_checkpoint_millis, Some(60_000), "staging stays on");
    assert!(!c.commit_logged.writes(), "logging is off");
    let derived = warnings(&env(&[]), &logged_off);
    assert_eq!(derived.len(), 1, "only opening is derived off: {derived:?}");
    assert!(
        derived[0].contains("commits.open_from_logged"),
        "{derived:?}"
    );
}

// docs/specs/job-framework slice 10
#[test]
fn the_per_user_task_cap_comes_from_the_register_and_defaults_to_four() {
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&[]), &none)).expect("valid");
    assert_eq!(c.plugins.tasks_per_owner_max, 4);
    let set = held(&[("serverless.tasks.per_owner.max", "3")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &set)).expect("valid");
    assert_eq!(c.plugins.tasks_per_owner_max, 3);
    for text in ["0", "33"] {
        let out = [("serverless.tasks.per_owner.max", text)];
        let c = NodeConfig::from_lookup(over(env(&[]), &held(&out))).expect("valid");
        assert_eq!(c.plugins.tasks_per_owner_max, 4, "{text}");
    }
}

#[test]
fn search_pipelines_come_from_the_register_and_their_variable_is_ignored_and_named() {
    let pairs = [("OSS_SEARCH_PIPELINES", "true")];
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert!(
        !c.authoring.search_pipelines,
        "the default, not the variable"
    );
    let warned = warnings(&env(&pairs), &none);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("OSS_SEARCH_PIPELINES"), "{}", warned[0]);
    assert!(
        warned[0].contains("serverless.search.pipelines.enabled"),
        "{}",
        warned[0]
    );
    let on = held(&[("serverless.search.pipelines.enabled", "true")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &on)).expect("valid");
    assert!(c.authoring.search_pipelines);
}

// docs/specs/page-cache-file-limits AC-5
#[test]
fn the_page_cache_limits_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let register = held(&[
        ("serverless.page_cache.heap_bytes", "67108864"),
        ("serverless.page_cache.demand_paging", "false"),
    ]);
    let vars = [("OSS_PAGE_CACHE_HEAP_BYTES", "999999999")];
    let e = env(&vars);
    let said = warnings(&e, &register);
    assert!(
        said.iter().any(|w| w.contains("OSS_PAGE_CACHE_HEAP_BYTES")
            && w.contains("serverless.page_cache.heap_bytes")),
        "{said:?}"
    );
    let config = NodeConfig::from_lookup(over(&e, &register)).expect("valid");
    assert_eq!(config.tuning.limits.heap_bytes, 64 << 20);
    assert!(!config.tuning.limits.demand_paging);
    let none = NodeConfig::from_lookup(over(&e, &held(&[]))).expect("valid");
    assert_eq!(
        none.tuning.limits.heap_bytes, 0,
        "default, not the variable"
    );
}

// docs/specs/page-cache-file-limits AC-5
#[test]
fn a_heap_bound_under_the_floor_is_named_in_a_warning() {
    let none = |_: &str| None;
    let said = warnings(
        &none,
        &held(&[("serverless.page_cache.heap_bytes", "1048576")]),
    );
    assert!(
        said.iter()
            .any(|w| w.contains("serverless.page_cache.heap_bytes") && w.contains("16777216")),
        "{said:?}"
    );
    for fine in ["0", "16777216", "33554432"] {
        let quiet = warnings(&none, &held(&[("serverless.page_cache.heap_bytes", fine)]));
        assert!(
            quiet.iter().all(|w| !w.contains("heap_bytes")),
            "{fine}: {quiet:?}"
        );
    }
}

fn held_none() -> Held {
    held(&[])
}

#[test]
fn the_system_index_patterns_come_from_the_register_and_their_variable_is_ignored_and_named() {
    let pairs = [("OSS_SYSTEM_INDEX_PATTERNS", ".env*")];
    let held = held(&[("serverless.system_indices.patterns", ".kibana*,.tasks")]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.snapshots.system_index_patterns, ".kibana*,.tasks");
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.snapshots.system_index_patterns, "");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("serverless.system_indices.patterns"));
}

#[test]
fn the_search_admission_knobs_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [
        ("OSS_SEARCH_SLOTS", "5"),
        ("OSS_SEARCH_SHARD_ACTION", "true"),
    ];
    let held = held(&[
        ("serverless.search.slots", "12"),
        ("serverless.search.slots.fair_share_pct", "40"),
        ("serverless.search.shard_action.enabled", "false"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.search_slots.slots, 12);
    assert_eq!(c.search_slots.fair_share_pct, 40);
    assert!(!c.search_shard_action);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(
        none.search_slots.slots, 0,
        "the default, not the environment's 5"
    );
    assert!(none.search_shard_action);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(warned.iter().any(|w| w.contains("serverless.search.slots")));
}

#[test]
fn the_plugin_bounds_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [("OSS_LTR_MAX_WINDOW", "5"), ("OSS_SQL_SIZE_LIMIT", "7")];
    let held = held(&[
        ("serverless.ltr.max_window", "500"),
        ("serverless.sql.size_limit", "50"),
        ("serverless.sql.max_buckets", "99"),
        ("serverless.geospatial.max_buckets_per_request", "8"),
        ("serverless.geospatial.index_fields", "false"),
        ("serverless.plugins.native.max_stuck", "2"),
        ("serverless.plugins.native.stuck_action", "exit"),
        ("serverless.ltr.cache_ttl", "9"),
        ("serverless.ltr.cache_bytes", "2097152"),
        ("serverless.sql.max_request_bytes", "4096"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.ltr_bounds.max_window, 500);
    assert_eq!(c.sql_bounds.size_limit, 50);
    assert_eq!(c.sql_bounds.max_buckets, 99);
    assert_eq!(c.geo.max_buckets, 8);
    assert!(!c.geo.fields);
    assert_eq!(c.plugins.native_stuck.max_stuck, 2);
    assert!(matches!(
        c.plugins.native_stuck.action,
        crate::plugins::StuckAction::Exit
    ));
    assert_eq!(c.ltr_bounds.cache_ttl_secs, 9);
    assert_eq!(c.ltr_bounds.cache_bytes, 2_097_152);
    assert_eq!(c.sql_bounds.max_request_bytes, 4_096);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.ltr_bounds.max_window, 1_000, "the default, not 5");
    assert_eq!(none.sql_bounds.size_limit, 200, "the default, not 7");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.ltr.max_window"))
    );
}

#[test]
fn the_warm_write_and_merge_knobs_come_from_the_register_and_their_variables_are_ignored_and_named()
{
    let pairs = [
        ("OSS_PAGE_CACHE_DIR", "/tmp/tier"),
        ("OSS_PAGE_CACHE_BYTES", "67108864"),
        ("OSS_WARM_WIDTH", "9"),
        ("OSS_WRITE_PIPELINE_DEPTH", "3"),
        ("OSS_WRITER_MERGE", "false"),
    ];
    let held = held(&[
        ("serverless.warm.on_join", "true"),
        ("serverless.warm.width", "3"),
        ("serverless.write.pipeline_depth", "5"),
        ("serverless.write.backpressure.max_in_flight", "64"),
        ("serverless.writer.merge.enabled", "true"),
        ("serverless.writer.merge.segments_per_tier", "4"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    let warm = c.page_cache.expect("tier").warm.expect("warm on");
    assert_eq!(warm.width, 3, "the register's 3, not the environment's 9");
    assert_eq!(c.write_pipeline_depth, 5);
    assert_eq!(c.write_limit.max_in_flight, 64);
    assert!(
        c.merge.enabled,
        "the register's true, not the environment's false"
    );
    assert_eq!(c.merge.segments_per_tier, 4);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert!(
        none.page_cache.expect("tier").warm.is_none(),
        "warm defaults off"
    );
    assert_eq!(none.write_pipeline_depth, 8);
    assert_eq!(none.write_limit.max_in_flight, 1024);
    assert!(none.merge.enabled, "merging defaults on");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 3, "{warned:?}");
fn the_snapshot_knobs_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [
        ("OSS_SNAPSHOTS_ENABLED", "true"),
        ("OSS_STOCK_REPO_ROOTS", "/env"),
        ("OSS_STOCK_RESTORE_FANOUT", "3"),
    ];
    let held = held(&[
        ("serverless.snapshots.enabled", "false"),
        ("serverless.snapshots.take.enabled", "false"),
        ("serverless.snapshots.restore.enabled", "false"),
        ("serverless.snapshots.take.capture_aliases", "true"),
        ("serverless.snapshots.take.partial_shards", "true"),
        ("serverless.snapshots.take.capture_global_state", "true"),
        ("serverless.snapshots.stock.enabled", "true"),
        ("serverless.snapshots.stock.fs_roots", "/srv/a,/srv/b"),
        ("serverless.snapshots.stock.s3_roots", "bkt/p"),
        ("serverless.snapshots.stock.restore_fanout", "16"),
        ("serverless.snapshots.stock.export.enabled", "true"),
        ("serverless.snapshots.stock.export.fs_roots", "/out"),
        ("serverless.snapshots.stock.export.s3_roots", "bkt/out"),
        ("serverless.snapshots.restore.background.enabled", "true"),
        ("serverless.snapshots.restore.background.max", "4"),
        ("serverless.snapshots.restore.background.grace_millis", "9"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held))
        .expect("valid")
        .snapshots;
    assert!(!c.enabled && !c.take && !c.restore);
    assert!(c.take_capture_aliases && c.take_partial_shards && c.take_capture_global_state);
    assert!(c.stock && c.stock_export && c.restore_background);
    assert_eq!(c.stock_fs_roots, "/srv/a,/srv/b");
    assert_eq!(c.stock_s3_roots, "bkt/p");
    assert_eq!(c.stock_export_fs_roots, "/out");
    assert_eq!(c.stock_export_s3_roots, "bkt/out");
    assert_eq!(c.stock_fanout, 16);
    assert_eq!(c.restore_background_max, 4);
    assert_eq!(c.restore_background_grace_millis, 9);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none()))
        .expect("valid")
        .snapshots;
    assert!(none.enabled && none.take && none.restore, "defaults on");
    assert!(!none.take_capture_aliases && !none.take_partial_shards);
    assert!(!none.take_capture_global_state && !none.restore_background);
    assert!(!none.stock && !none.stock_export);
    assert_eq!(none.stock_fs_roots, "", "not the environment's /env");
    assert_eq!(none.stock_s3_roots, "");
    assert_eq!(none.stock_export_fs_roots, "");
    assert_eq!(none.stock_export_s3_roots, "");
    assert_eq!(none.stock_fanout, 8, "not the environment's 3");
    assert_eq!(none.restore_background_max, 2);
    assert_eq!(none.restore_background_grace_millis, 30_000);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 3, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.snapshots.stock.fs_roots"))
    );
}

#[test]
fn a_snapshot_value_out_of_its_range_falls_back_to_its_default_and_is_named() {
    for (key, field) in [
        ("serverless.snapshots.stock.restore_fanout", "fanout"),
        ("serverless.snapshots.restore.background.max", "max"),
        (
            "serverless.snapshots.restore.background.grace_millis",
            "grace",
        ),
    ] {
        let bad = held(&[(key, "100000000")]);
        let c = NodeConfig::from_lookup(over(env(&[]), &bad))
            .expect("valid")
            .snapshots;
        assert_eq!(
            (
                c.stock_fanout,
                c.restore_background_max,
                c.restore_background_grace_millis
            ),
            (8, 2, 30_000),
            "{field}"
        );
        assert!(warnings(&env(&[]), &bad).iter().any(|w| w.contains(key)));
    }
}
