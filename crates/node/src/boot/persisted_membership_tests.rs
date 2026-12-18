use super::tests::{env, held};
use super::{over, warnings};
use crate::boot::config::NodeConfig;

#[test]
fn the_membership_knobs_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [
        ("OSS_MEMBERSHIP_PROVIDER", "kubernetes"),
        ("OSS_MEMBERSHIP_K8S_SERVICE", "from-env"),
        ("OSS_MEMBERSHIP_POLL_MS", "9000"),
        ("OSS_MEMBERSHIP_K8S_API", "https://api.example"),
    ];
    let set = held(&[
        ("serverless.membership.provider", "kubernetes"),
        ("serverless.membership.poll_ms", "3000"),
        ("serverless.membership.kubernetes.service", "oss"),
        ("serverless.membership.kubernetes.namespace", "search"),
        ("serverless.membership.kubernetes.port_name", "xport"),
        (
            "serverless.membership.kubernetes.pod_name_is_node_id",
            "true",
        ),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &set)).expect("valid");
    assert_eq!(c.membership.provider, "kubernetes");
    assert_eq!(c.membership.poll.as_millis(), 3000);
    let k = c.membership.kubernetes.expect("kubernetes");
    assert_eq!(k.service, "oss", "not the environment's from-env");
    assert_eq!(k.namespace.as_deref(), Some("search"));
    assert_eq!(k.port_name, "xport");
    assert!(k.pod_is_node_id);
    assert_eq!(
        k.api, "https://api.example",
        "the API address stays in the environment"
    );
    let warned = warnings(&env(&pairs), &set);
    assert_eq!(warned.len(), 3, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.membership.provider"))
    );
}

#[test]
fn with_nothing_in_the_register_the_provider_is_the_leases_alone() {
    let pairs = [("OSS_MEMBERSHIP_PROVIDER", "kubernetes")];
    let c = NodeConfig::from_lookup(over(env(&pairs), &held(&[]))).expect("valid");
    assert_eq!(c.membership.provider, "s3-lease", "not the environment's");
    assert!(c.membership.kubernetes.is_none());
    assert_eq!(c.membership.poll.as_millis(), 2000);
}

#[test]
fn a_provider_the_node_cannot_run_falls_back_to_the_leases_with_a_warning() {
    for (pairs, why) in [
        (
            &[("serverless.membership.provider", "zookeeper")][..],
            "unknown name",
        ),
        (
            &[("serverless.membership.provider", "kubernetes")][..],
            "no service",
        ),
        (
            &[
                ("serverless.membership.provider", "kubernetes"),
                ("serverless.membership.kubernetes.service", "a/../b"),
            ][..],
            "service is not a DNS label",
        ),
        (
            &[("serverless.membership.provider", "plugin:X")][..],
            "bad plugin id",
        ),
    ] {
        let set = held(pairs);
        let c = NodeConfig::from_lookup(over(env(&[]), &set)).expect(why);
        assert_eq!(c.membership.provider, "s3-lease", "{why}");
        assert!(c.membership.kubernetes.is_none(), "{why}");
        let warned = warnings(&env(&[]), &set);
        assert!(
            warned.iter().any(|w| w.contains("serverless.membership")),
            "{why}: {warned:?}"
        );
    }
}

#[test]
fn a_namespace_that_is_not_a_dns_label_is_ignored_and_a_good_plugin_provider_is_kept() {
    let set = held(&[
        ("serverless.membership.provider", "kubernetes"),
        ("serverless.membership.kubernetes.service", "oss"),
        ("serverless.membership.kubernetes.namespace", "x?y=1"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&[]), &set)).expect("valid");
    let k = c.membership.kubernetes.expect("kubernetes");
    assert_eq!(k.namespace, None, "an injected path is not used");
    assert!(
        warnings(&env(&[]), &set)
            .iter()
            .any(|w| w.contains("namespace"))
    );
    let plugin = held(&[("serverless.membership.provider", "plugin:kube-1")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &plugin)).expect("valid");
    assert_eq!(c.membership.provider, "plugin:kube-1");
}

#[test]
fn a_poll_period_outside_its_bounds_in_the_register_falls_back_to_the_default() {
    for bad in ["999", "30001", "abc"] {
        let set = held(&[("serverless.membership.poll_ms", bad)]);
        let c = NodeConfig::from_lookup(over(env(&[]), &set)).expect(bad);
        assert_eq!(c.membership.poll.as_millis(), 2000, "{bad}");
    }
}

#[test]
fn the_seeds_provider_in_the_register_is_kept_without_a_warning() {
    let set = held(&[("serverless.membership.provider", "seeds")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &set)).expect("valid");
    assert_eq!(c.membership.provider, "seeds");
    assert!(warnings(&env(&[]), &set).is_empty());
}
