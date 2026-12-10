use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use oss_blob::{BlobStore, FsStore};
use oss_meta::ClusterConfig;
use oss_types::settings::Source;

use super::{moved, node_config, over, refusals, warnings};
use crate::boot::config::NodeConfig;

#[path = "persisted_bulk_tests.rs"]
mod bulk;
#[path = "persisted_merge_tests.rs"]
mod merge;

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

// docs/specs/ebs-settings AC-1
#[test]
fn the_copy_settings_are_read_from_the_register_and_their_variables_ignored() {
    let local = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];
    let pairs = [
        local[0],
        local[1],
        ("OSS_EBS_COPY_CONFIRM", "true"),
        ("OSS_EBS_COPY_CONFIRM_WORKERS", "9"),
        ("OSS_EBS_PUBLISH_AFTER_COPIES", "observe"),
        ("OSS_EBS_MIN_COPIES", "5"),
    ];
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    let copies = c.local_copy.expect("copies");
    assert_eq!(copies.confirm, None, "the holder is off by default");
    assert_eq!(c.publish_after_copies, None, "the gate is off by default");
    let warned = warnings(&env(&pairs), &none);
    for key in [
        "serverless.copies.holder.enabled",
        "serverless.copies.confirm.workers",
        "serverless.copies.publish_gate",
        "serverless.copies.min",
    ] {
        // Each moved variable set is named with its setting.
        assert!(warned.iter().any(|w| w.contains(key)), "{key}: {warned:?}");
    }
    let set = held(&[
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.copies.confirm.workers", "9"),
        ("serverless.copies.confirm.queue", "17"),
        ("serverless.copies.publish_gate", "enforce"),
        ("serverless.copies.min", "1"),
        ("serverless.copies.confirm_timeout_millis", "2500"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&local), &set)).expect("valid");
    let lane = c.local_copy.expect("copies").confirm.expect("holder on");
    assert_eq!((lane.workers, lane.queue), (9, 17));
    let gate = c.publish_after_copies.expect("gate on");
    assert!(gate.enforce);
    assert_eq!(
        (gate.rule.min_copies(), gate.rule.min_zones()),
        (1, 1),
        "zones capped at the copies, not refused"
    );
    assert_eq!(gate.deadline_millis, 2500);
}

// docs/specs/ebs-settings AC-2
#[test]
fn an_enforcing_variable_the_register_does_not_match_refuses_the_start() {
    let enforce = [("OSS_EBS_PUBLISH_AFTER_COPIES", "enforce")];
    let err = refusals(&env(&enforce), &held(&[])).expect_err("refused");
    assert!(err.contains("serverless.copies.publish_gate"), "{err}");
    let observe = held(&[("serverless.copies.publish_gate", "observe")]);
    assert!(
        refusals(&env(&enforce), &observe).is_err(),
        "observe is weaker"
    );
    let enforced = held(&[("serverless.copies.publish_gate", "enforce")]);
    assert_eq!(refusals(&env(&enforce), &enforced), Ok(()));
    let weaker = [("OSS_EBS_PUBLISH_AFTER_COPIES", "observe")];
    assert_eq!(refusals(&env(&weaker), &held(&[])), Ok(()), "only warned");
}

// docs/specs/ebs-settings AC-4
#[test]
fn the_holder_switch_leaves_a_node_that_holds_for_nobody_starting_and_warned() {
    let on = held(&[("serverless.copies.holder.enabled", "true")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &on)).expect("starts");
    assert_eq!(c.local_copy, None, "no directory: no copies, nothing held");
    let warned = warnings(&env(&[]), &on);
    assert!(
        warned.iter().any(|w| w.contains("OSS_LOCAL_COPY_DIR")),
        "{warned:?}"
    );
    let buckets = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
        ("OSS_BUCKETS_ENABLED", "true"),
    ];
    let c = NodeConfig::from_lookup(over(env(&buckets), &on)).expect("starts");
    assert_eq!(c.local_copy.expect("copies").confirm, None);
    let warned = warnings(&env(&buckets), &on);
    assert!(warned.iter().any(|w| w.contains("buckets")), "{warned:?}");
    let holder = &buckets[..2];
    let c = NodeConfig::from_lookup(over(env(holder), &on)).expect("starts");
    assert!(c.local_copy.expect("copies").confirm.is_some());
    assert!(
        !warnings(&env(holder), &on)
            .iter()
            .any(|w| w.contains("confirms no copies")),
        "a holder is not warned"
    );
}

// docs/specs/ebs-peer-reads AC-8
#[test]
fn the_peer_read_lane_is_read_from_the_register_and_needs_local_copies() {
    let copies = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];
    let none = held(&[]);
    let off = NodeConfig::from_lookup(over(env(&[]), &none)).expect("valid");
    assert_eq!(off.peer_reads, None, "no local copies, nothing to serve");
    let lane = NodeConfig::from_lookup(over(env(&copies), &none)).expect("valid");
    let lane = lane.peer_reads.expect("served");
    assert_eq!((lane.workers, lane.queue), (2, 32));
    let set = held(&[
        ("serverless.copies.peer_reads.workers", "6"),
        ("serverless.copies.peer_reads.queue", "200"),
    ]);
    let lane = NodeConfig::from_lookup(over(env(&copies), &set)).expect("valid");
    let lane = lane.peer_reads.expect("served");
    assert_eq!((lane.workers, lane.queue), (6, 200));
    // A refused value takes the default; the environment never sets it.
    let bad = held(&[("serverless.copies.peer_reads.workers", "0")]);
    let mut pairs = copies.to_vec();
    pairs.push(("serverless.copies.peer_reads.queue", "7"));
    let lane = NodeConfig::from_lookup(over(env(&pairs), &bad)).expect("valid");
    let lane = lane.peer_reads.expect("served");
    assert_eq!((lane.workers, lane.queue), (2, 32));
    let warned = warnings(&env(&copies), &bad);
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.copies.peer_reads.workers")),
        "{warned:?}"
    );
    // Past the eight workers a lane may have.
    let many = held(&[("serverless.copies.peer_reads.workers", "9")]);
    let lane = NodeConfig::from_lookup(over(env(&copies), &many)).expect("valid");
    assert_eq!(lane.peer_reads.expect("served").workers, 2);
}

// docs/specs/ebs-peer-reads AC-9
#[test]
fn the_zone_is_the_node_attribute_the_registers_awareness_names() {
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&[]), &none)).expect("valid");
    assert_eq!(c.zone, None, "no attribute, no zone");
    let pairs = [("OSS_NODE_ATTR_ZONE", " us-east-1a ")];
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("us-east-1a"));
    let blank = [("OSS_NODE_ATTR_ZONE", "  ")];
    let c = NodeConfig::from_lookup(over(env(&blank), &none)).expect("valid");
    assert_eq!(c.zone, None);
    // The register names another attribute: that one is the zone.
    let rack = held(&[(
        "cluster.routing.allocation.awareness.attributes",
        " , rack_id,zone",
    )]);
    let pairs = [
        ("OSS_NODE_ATTR_ZONE", "us-east-1a"),
        ("OSS_NODE_ATTR_RACK_ID", "r7"),
    ];
    let c = NodeConfig::from_lookup(over(env(&pairs), &rack)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("r7"));
    // The array form, as stock writes a list.
    let array = held(&[
        ("cluster.routing.allocation.awareness.attributes.0", " "),
        (
            "cluster.routing.allocation.awareness.attributes.1",
            "rack_id",
        ),
    ]);
    let pairs = [
        ("OSS_NODE_ATTR_ZONE", "us-east-1a"),
        ("OSS_NODE_ATTR_RACK_ID", "r9"),
    ];
    let c = NodeConfig::from_lookup(over(env(&pairs), &array)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("r9"));
    // The environment never names the awareness attribute.
    let pairs = [
        ("cluster.routing.allocation.awareness.attributes", "rack_id"),
        ("OSS_NODE_ATTR_ZONE", "us-east-1a"),
    ];
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("us-east-1a"));
}
