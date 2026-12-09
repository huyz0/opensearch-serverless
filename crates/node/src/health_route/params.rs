//! Query parameter declarations for cluster and CAT health routes.

/// Shared health request hints without table-specific formatting.
pub(super) const CLUSTER_PARAMS: &[&str] = &[
    "wait_for_status",
    "wait_for_nodes",
    "wait_for_active_shards",
    "wait_for_events",
    "wait_for_no_relocating_shards",
    "wait_for_no_initializing_shards",
    "level",
    "timeout",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
    "expand_wildcards",
    "awareness_attribute",
    "ensure_node_weighed_in",
];

/// CAT health's table formatting options and the shared health request hints.
pub(super) const CAT_PARAMS: &[&str] = &[
    "wait_for_status",
    "wait_for_nodes",
    "wait_for_active_shards",
    "wait_for_events",
    "wait_for_no_relocating_shards",
    "wait_for_no_initializing_shards",
    "level",
    "timeout",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
    "expand_wildcards",
    "awareness_attribute",
    "ensure_node_weighed_in",
    "ts",
    "time",
    "help",
    "format",
    "v",
    "h",
    "s",
];

/// `wait_for_nodes` read as a condition; a 400 for text that is none.
pub(super) fn wait_for_nodes(
    text: Option<&str>,
) -> Result<Option<oss_coordinator::cluster::health::NodeCondition>, oss_rest::RestError> {
    let Some(text) = text else {
        return Ok(None);
    };
    oss_coordinator::cluster::health::NodeCondition::parse(text)
        .map(Some)
        .ok_or_else(|| {
            // ALLOC: error path; one message.
            crate::route_util::refuse(
                400,
                "invalid_parameter",
                format!(
                    "wait_for_nodes must be a number, or one of >=N, >N, <=N, <N, ge(N), gt(N), \
                     le(N), lt(N); got [{text}]"
                ),
            )
        })
}
