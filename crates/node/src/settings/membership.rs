//! Membership provider settings: which provider tells the node who might be
//! in the fleet, how often it is asked, and the Kubernetes provider's
//! service. Each is read from the register once at node start.
//!
//! The Kubernetes API address, the token file and the CA file stay
//! environment variables: the first decides where the pod's bearer token is
//! sent, so a settings write must not move it, and the others are node-local
//! paths.

use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, StrSetting};

/// `serverless.membership.provider` (`OSS_MEMBERSHIP_PROVIDER`).
pub const PROVIDER: StrSetting = StrSetting::new(
    "serverless.membership.provider",
    "s3-lease",
    Scope::Node,
    "Which provider tells the node who might be in the fleet: s3-lease (the leases alone, the default), seeds (a first view from discovery.seed_hosts, then views pulled from random peers), kubernetes, or plugin:<id>. A name the build lacks refuses the node's start. Read at node start.",
);

/// `serverless.membership.poll_ms` (`OSS_MEMBERSHIP_POLL_MS`).
pub const POLL_MILLIS: LongSetting = LongSetting::new(
    "serverless.membership.poll_ms",
    2_000,
    1_000,
    30_000,
    Scope::Node,
    "How often a provider that has something to poll is asked, in milliseconds. Read at node start.",
);

/// `serverless.membership.kubernetes.service` (`OSS_MEMBERSHIP_K8S_SERVICE`).
pub const K8S_SERVICE: StrSetting = StrSetting::new(
    "serverless.membership.kubernetes.service",
    "",
    Scope::Node,
    "The headless service that lists the fleet; required when the provider is kubernetes. Read at node start.",
);

/// `serverless.membership.kubernetes.namespace` (`OSS_MEMBERSHIP_K8S_NAMESPACE`).
pub const K8S_NAMESPACE: StrSetting = StrSetting::new(
    "serverless.membership.kubernetes.namespace",
    "",
    Scope::Node,
    "The service's namespace; empty reads the pod's service account namespace file. Read at node start.",
);

/// `serverless.membership.kubernetes.port_name` (`OSS_MEMBERSHIP_K8S_PORT_NAME`).
pub const K8S_PORT_NAME: StrSetting = StrSetting::new(
    "serverless.membership.kubernetes.port_name",
    "transport",
    Scope::Node,
    "The name of the transport port in an endpoint slice. Read at node start.",
);

/// `serverless.membership.kubernetes.pod_name_is_node_id` (`OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID`).
pub const K8S_POD_NAME_IS_NODE_ID: BoolSetting = BoolSetting::new(
    "serverless.membership.kubernetes.pod_name_is_node_id",
    false,
    Scope::Node,
    "Whether the deployer sets node.name from the pod name, so a pod name is a node id. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    PROVIDER.setting(),
    POLL_MILLIS.setting(),
    K8S_SERVICE.setting(),
    K8S_NAMESPACE.setting(),
    K8S_PORT_NAME.setting(),
    K8S_POD_NAME_IS_NODE_ID.setting(),
];
