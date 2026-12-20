//! The vector warm's and the nested objects' variables.

use std::sync::{Mutex, PoisonError};

use super::{FS, lookup, with};
use crate::boot::config::*;

/// `apply` sets process-wide switches (the vector warm, the ramp), so the
/// tests that call it take turns.
static APPLY: Mutex<()> = Mutex::new(());

// docs/specs/reader-vector-warm AC-5
#[test]
fn the_vector_warm_is_at_the_first_knn_search_unless_asked_to_be_at_open() {
    let c = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    assert!(!c.vector_warm_at_open);
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_VECTOR_WARM_AT_OPEN", "true")])))
        .expect("valid");
    assert!(c.vector_warm_at_open);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_VECTOR_WARM_AT_OPEN", "yes")]))).is_err());
}

// docs/specs/reader-vector-warm AC-5
#[test]
fn the_variable_reaches_the_engine() {
    let _turn = APPLY.lock().unwrap_or_else(PoisonError::into_inner);
    let mut node = crate::assemble::Config::new("", "n1", [0; 6]);
    let on = NodeConfig::from_lookup(lookup(&with(&[("OSS_VECTOR_WARM_AT_OPEN", "true")])))
        .expect("valid");
    super::super::apply::apply(&on, &mut node);
    assert!(oss_reader::vector_warm::at_open());
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_READER_RAMP_MAX_SECS", "0")])))
        .expect("valid");
    super::super::apply::apply(&off, &mut node);
    assert!(!oss_reader::vector_warm::at_open());
}

// docs/specs/nested-fields AC-9
#[test]
fn nested_is_on_by_default_and_turned_off_by_its_variable() {
    let c = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    assert!(c.nested);
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_NESTED", "false")]))).expect("valid");
    assert!(!c.nested);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_NESTED", "yes")]))).is_err());
}

// docs/specs/geospatial AC-11
#[test]
fn geo_fields_are_on_by_default_and_turned_off_by_their_variable() {
    let c = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    assert!(c.geo.fields);
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_GEOSPATIAL_FIELDS", "false")])))
        .expect("valid");
    assert!(!c.geo.fields);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_GEOSPATIAL_FIELDS", "yes")]))).is_err());
}

// docs/specs/geospatial slice 8c
#[test]
fn geo_bucket_bound_defaults_to_64_and_is_read_in_its_range() {
    let c = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    assert_eq!(c.geo.max_buckets, 64);
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_GEOSPATIAL_MAX_BUCKETS", "7")])))
        .expect("valid");
    assert_eq!(c.geo.max_buckets, 7);
    for bad in ["0", "4097", "many"] {
        assert!(
            NodeConfig::from_lookup(lookup(&with(&[("OSS_GEOSPATIAL_MAX_BUCKETS", bad)]))).is_err(),
            "{bad}"
        );
    }
}

// docs/specs/painless-script-score AC-1
#[test]
fn painless_source_is_compiled_by_default_and_refused_when_its_variable_says_so() {
    let c = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    assert!(c.painless_native_compile);
    let off = NodeConfig::from_lookup(lookup(&with(&[(
        "OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE",
        "false",
    )])))
    .expect("valid");
    assert!(!off.painless_native_compile);
    let on = NodeConfig::from_lookup(lookup(&with(&[(
        "OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE",
        "true",
    )])))
    .expect("valid");
    assert!(on.painless_native_compile);
    assert!(
        NodeConfig::from_lookup(lookup(&with(&[(
            "OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE",
            "yes"
        )])))
        .is_err()
    );
}

// docs/specs/reader-slow-start, Switch
#[test]
fn the_reader_ramp_is_on_by_default_off_at_zero_and_its_bounds_are_checked() {
    let c = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    assert_eq!((c.reader_ramp.max, c.reader_ramp.min), (300, 30));
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_READER_RAMP_MAX_SECS", "0")])))
        .expect("valid");
    assert_eq!(c.reader_ramp.max, 0);
    for bad in [
        ("OSS_READER_RAMP_MAX_SECS", "-1"),
        ("OSS_READER_RAMP_MAX_SECS", "x"),
    ] {
        assert!(
            NodeConfig::from_lookup(lookup(&with(&[bad]))).is_err(),
            "{bad:?}"
        );
    }
    let min_above = [
        ("OSS_READER_RAMP_MAX_SECS", "20"),
        ("OSS_READER_RAMP_MIN_SECS", "40"),
    ];
    assert!(NodeConfig::from_lookup(lookup(&with(&min_above))).is_err());
}

// docs/specs/reader-slow-start, Switch
#[test]
fn the_ramp_variables_reach_placement() {
    let _turn = APPLY.lock().unwrap_or_else(PoisonError::into_inner);
    let mut node = crate::assemble::Config::new("", "n1", [0; 6]);
    let on = NodeConfig::from_lookup(lookup(&with(&[]))).expect("valid");
    super::super::apply::apply(&on, &mut node);
    let set = oss_cluster::placement::ramp_config();
    assert_eq!((set.min_ms, set.max_ms), (30_000, 300_000));
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_READER_RAMP_MAX_SECS", "0")])))
        .expect("valid");
    super::super::apply::apply(&off, &mut node);
    assert!(!oss_cluster::placement::ramp_config().is_on());
}

// docs/specs/ml-commons AC-17
#[test]
fn ml_commons_is_on_by_default_and_turned_off_by_its_variable() {
    let c = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(c.plugins.ml);
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_ML", "false")]))).expect("valid");
    assert!(!c.plugins.ml);
    let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_ML", "maybe")])));
    assert!(c.is_err());
}

#[test]
fn the_membership_provider_defaults_to_the_leases_and_two_seconds() {
    let c = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert_eq!(c.membership.provider, "s3-lease");
    assert_eq!(c.membership.poll, std::time::Duration::from_secs(2));
    let set = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_MEMBERSHIP_PROVIDER", "s3-lease"),
        ("OSS_MEMBERSHIP_POLL_MS", "30000"),
    ])))
    .expect("valid");
    assert_eq!(set.membership.poll, std::time::Duration::from_secs(30));
}

#[test]
fn an_unknown_membership_provider_or_a_period_outside_bounds_is_refused() {
    for (key, bad) in [
        ("OSS_MEMBERSHIP_PROVIDER", "zookeeper"),
        ("OSS_MEMBERSHIP_POLL_MS", "999"),
        ("OSS_MEMBERSHIP_POLL_MS", "30001"),
    ] {
        let err = NodeConfig::from_lookup(lookup(&with(&[(key, bad)]))).expect_err(key);
        assert!(err.contains(key), "{err}");
    }
}

#[test]
fn the_kubernetes_provider_needs_its_service_and_reads_its_settings() {
    let err = NodeConfig::from_lookup(lookup(&with(&[("OSS_MEMBERSHIP_PROVIDER", "kubernetes")])))
        .expect_err("no service");
    assert!(err.contains("OSS_MEMBERSHIP_K8S_SERVICE"), "{err}");
    let c = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_MEMBERSHIP_PROVIDER", "kubernetes"),
        ("OSS_MEMBERSHIP_K8S_SERVICE", "oss"),
        ("OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID", "true"),
    ])))
    .expect("valid");
    let k = c.membership.kubernetes.expect("kubernetes");
    assert_eq!(
        (k.service.as_str(), k.namespace, k.port_name.as_str()),
        ("oss", None, "transport")
    );
    assert!(k.pod_is_node_id);
    assert!(k.token_file.ends_with("serviceaccount/token"));
    assert!(
        NodeConfig::from_lookup(lookup(FS))
            .expect("valid")
            .membership
            .kubernetes
            .is_none()
    );
}

#[test]
fn a_plugin_provider_is_named_plugin_colon_its_id() {
    let c = NodeConfig::from_lookup(lookup(&with(&[(
        "OSS_MEMBERSHIP_PROVIDER",
        "plugin:kube-1",
    )])))
    .expect("valid");
    assert_eq!(c.membership.provider, "plugin:kube-1");
    for bad in ["plugin:", "plugin:K", "plugin:a b", "plugin:1x", "plugin:x"] {
        let err = NodeConfig::from_lookup(lookup(&with(&[("OSS_MEMBERSHIP_PROVIDER", bad)])))
            .expect_err(bad);
        assert!(err.contains("OSS_MEMBERSHIP_PROVIDER"), "{err}");
    }
}

#[test]
fn the_lease_peer_view_is_on_unless_set_off_and_a_bad_value_is_refused() {
    assert!(
        NodeConfig::from_lookup(lookup(FS))
            .expect("valid")
            .lease_peer_view
    );
    let off =
        NodeConfig::from_lookup(lookup(&with(&[("OSS_LEASE_PEER_VIEW", "false")]))).expect("valid");
    assert!(!off.lease_peer_view);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_LEASE_PEER_VIEW", "maybe")]))).is_err());
}

#[test]
fn the_seeds_provider_is_chosen_by_name_and_its_seed_hosts_read_and_bad_ones_refused() {
    let plain = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert_eq!(
        plain.membership.provider, "s3-lease",
        "the leases stay the default"
    );
    assert!(plain.membership.seeds.is_empty());
    let seeded = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_MEMBERSHIP_PROVIDER", "seeds"),
        ("OSS_DISCOVERY_SEED_HOSTS", "a.example, 10.0.0.2:9400"),
    ])))
    .expect("valid");
    assert_eq!(seeded.membership.provider, "seeds");
    assert_eq!(seeded.membership.seeds, ["a.example:9300", "10.0.0.2:9400"]);
    let bad = ("OSS_DISCOVERY_SEED_HOSTS", "a.example:x");
    let refused =
        NodeConfig::from_lookup(lookup(&with(&[("OSS_MEMBERSHIP_PROVIDER", "seeds"), bad])));
    assert!(
        refused.is_err_and(|e| e.contains("OSS_DISCOVERY_SEED_HOSTS")),
        "with seeds, a bootstrap value that is not an address refuses the start"
    );
    let other = NodeConfig::from_lookup(lookup(&with(&[bad]))).expect("another provider starts");
    assert!(
        other.membership.seeds.is_empty(),
        "and does not read the seeds"
    );
}
