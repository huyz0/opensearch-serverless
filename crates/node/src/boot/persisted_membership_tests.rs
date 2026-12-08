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
