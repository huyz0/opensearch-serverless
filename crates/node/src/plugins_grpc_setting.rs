//! Whether this node loads the gRPC plugins its policy names.

use oss_types::settings::{BoolSetting, Scope, Setting};

/// `serverless.plugins.grpc.enabled`: load the plugins the policy names with
/// `"tier":"grpc"`, each described once at start over its socket. On by
/// default, as every plugin is; `OSS_PLUGINS_GRPC=false` loads none, the
/// opt-out of the one tier that opens an outbound connection.
pub const PLUGINS_GRPC_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.plugins.grpc.enabled",
    true,
    Scope::Node,
    "Load the gRPC plugins the policy names, each reached over the socket it names.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[PLUGINS_GRPC_ENABLED.setting()];
