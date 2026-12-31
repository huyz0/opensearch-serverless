//! The require, include and exclude node filters of one settings scope,
//! read once a round.
//!
//! Java keeps the cluster filters in the decider, updated when the
//! settings change, and the index filters on `IndexMetadata`, built with
//! it; a round here reads each scope once, on first use.

use oss_stock_cluster_state::wire::settings::Settings;

use super::node_filters::{NodeFilters, Op};

/// One scope's filters: `<prefix>.require.*`, `.include.*` and
/// `.exclude.*`.
pub(crate) struct FilterGroups {
    /// Every attribute must match.
    pub(crate) require: Option<NodeFilters>,
    /// Some attribute must match.
    pub(crate) include: Option<NodeFilters>,
    /// No attribute may match.
    pub(crate) exclude: Option<NodeFilters>,
}

impl FilterGroups {
    /// The groups under `prefix` (`cluster.routing.allocation` or
    /// `index.routing.allocation`) in `settings`.
    pub(crate) fn read(settings: &Settings, prefix: &str) -> Self {
        let group =
            |kind: &str, op| NodeFilters::from_settings(settings, &format!("{prefix}.{kind}."), op);
        Self {
            require: group("require", Op::And),
            include: group("include", Op::Or),
            exclude: group("exclude", Op::Or),
        }
    }
}
