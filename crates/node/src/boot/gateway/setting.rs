//! Settings of a managed branch gateway, read once when the node starts.
//!
//! A managed child serves only document routes, so it cannot take a
//! `PUT /_cluster/settings` of its own. Set these on the source cluster
//! before the child is created: a child reads the cluster register it
//! inherits from its source until it writes one of its own.

use oss_types::settings::{LongSetting, Scope, Setting, Source, StrSetting};

/// `serverless.branch.cancellation_peer` (was `OSS_BRANCH_CHECK_PEER`): the
/// node ID of a trusted source peer that answers a gateway's cancellation
/// polls, so overlapping gateways share one register read. Empty, the
/// default, reads the access register directly.
pub(crate) const CANCELLATION_PEER: StrSetting = StrSetting::new(
    "serverless.branch.cancellation_peer",
    "",
    Scope::Node,
    "Node ID of the source peer that answers a branch gateway's cancellation polls; empty reads the register directly.",
);

/// `serverless.branch.cancellation_poll_millis`: how often a gateway with
/// requests in flight reads the access register to learn of a revocation.
/// Each poll is one GET (two for a paged registration) while any request
/// or authorized TLS connection is tracked, including an idle keepalive
/// connection, and none once nothing is tracked. A revocation interrupts
/// running requests within one period; a finished response is checked
/// against the register directly whatever the period. The default, 1000 ms,
/// was chosen by two independent reviews: 3,600 GETs an hour for a busy
/// gateway instead of 72,000 at 50 ms.
pub(crate) const CANCELLATION_POLL_MILLIS: LongSetting = LongSetting::new(
    "serverless.branch.cancellation_poll_millis",
    1000,
    10,
    60_000,
    Scope::Node,
    "How often a busy branch gateway checks the access register for a revocation.",
);

/// `serverless.branch.gateway_max_operations`: the most requests, and
/// separately the most TLS connections, a gateway tracks for cancellation
/// at once. Past it a new one is refused with 503.
pub(crate) const GATEWAY_MAX_OPERATIONS: LongSetting = LongSetting::new(
    "serverless.branch.gateway_max_operations",
    256,
    1,
    65_536,
    Scope::Node,
    "The most requests, and separately TLS connections, a branch gateway tracks at once.",
);

/// Every setting this module defines, for the node's registry.
pub(crate) static SETTINGS: &[&Setting] = &[
    CANCELLATION_PEER.setting(),
    CANCELLATION_POLL_MILLIS.setting(),
    GATEWAY_MAX_OPERATIONS.setting(),
];

/// Sets the gateway's poll period and operation bound in `config` from the
/// cluster register `held`. The cancellation peer reaches the config as a
/// moved knob, through the same register.
///
/// # Errors
/// A value that is no integer or is out of bounds.
pub(crate) fn read(config: &mut super::super::NodeConfig, held: &dyn Source) -> Result<(), String> {
    config.branch_poll_millis = CANCELLATION_POLL_MILLIS
        .get(held)
        .map_err(|e| e.message)?
        .unsigned_abs();
    config.branch_max_operations =
        usize::try_from(GATEWAY_MAX_OPERATIONS.get(held).map_err(|e| e.message)?)
            .unwrap_or(usize::MAX);
    Ok(())
}
