//! Whether this node serves index state management.

use std::sync::atomic::{AtomicBool, Ordering};

use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

/// `serverless.ism.enabled`: serve `/_plugins/_ism` and `/_opendistro/_ism`,
/// the stock plugin's routes, natively. On by default, as every plugin is;
/// `OSS_ISM=false` turns it off, and those paths then answer as an unknown route.
pub const ISM_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.ism.enabled",
    true,
    Scope::Node,
    "Serve the index state management plugin's policy routes over document sets in the object \
     store.",
);

/// `serverless.ism.history.enabled`: the runner leaves one document in the
/// history index for each step that changes a managed index's record. Off by
/// default: each is a write through the node's log, and what they cost per
/// step has not been measured on a booted node. `OSS_ISM_HISTORY=true` turns
/// it on.
pub const ISM_HISTORY: BoolSetting = BoolSetting::new(
    "serverless.ism.history.enabled",
    false,
    Scope::Node,
    "Leave a document in the index state management history index for each step that changes a \
     managed index's record.",
);

/// `serverless.ism.action_timeout_millis`: how long one action of a step (a
/// rollover, a delete, a snapshot take, a notification) may take before the
/// step fails and is retried as the policy says. Below the step's claim of
/// ten minutes, so an action never outlives it. Dynamic.
pub const ISM_ACTION_TIMEOUT_MS: IntSetting = IntSetting::new(
    "serverless.ism.action_timeout_millis",
    300_000,
    1_000,
    540_000,
    Scope::Node,
    "How long, in milliseconds, one action of an index state management step may take before \
     the step fails; below the ten minutes a step's claim stands.",
)
.dynamic();

/// `serverless.ism.actions.accept_noop`: whether a policy may carry the
/// `force_merge` and `index_priority` actions, which the runner then reports
/// as skipped. Both only tune cost or recovery order, so skipping them changes
/// no answer and sends no request; hot-warm policies from stock tutorials and
/// Dashboards carry them. Off, a policy naming either is refused at put, as
/// before. `close` and `open` are never accepted: stock makes the index
/// unsearchable and here it would stay live. Dynamic.
pub const ISM_NOOP_ACTIONS: BoolSetting = BoolSetting::new(
    "serverless.ism.actions.accept_noop",
    true,
    Scope::Node,
    "Accept the force_merge and index_priority actions in a policy and skip them at run, \
     instead of refusing the policy.",
)
.dynamic();

/// `serverless.ism.actions.close_open`: whether a policy may carry the `close`
/// and `open` actions. `close` sets `index.blocks.read` and `index.blocks.write`, `open` lifts
/// both: searches, counts and gets by id then answer 403 `cluster_block_exception`, and a write
/// is refused, where stock answers `index_closed_exception`. A reader holding the shard open
/// stops answering within `serverless.search.read_block_recheck_millis`; at 0 there it only
/// stops at its next open. Dynamic.
pub const ISM_CLOSE_OPEN: BoolSetting = BoolSetting::new(
    "serverless.ism.actions.close_open",
    true,
    Scope::Node,
    "Accept the close and open actions in a policy and run them as read and write blocks, \
     instead of refusing the policy.",
)
.dynamic();

static CLOSE_OPEN_ACCEPTED: AtomicBool = AtomicBool::new(true);

/// Sets whether `close` and `open` are accepted in a policy.
pub fn set_close_open_accepted(on: bool) {
    CLOSE_OPEN_ACCEPTED.store(on, Ordering::Relaxed);
}

/// Whether `close` and `open` are accepted in a policy.
#[must_use]
pub fn close_open_accepted() -> bool {
    CLOSE_OPEN_ACCEPTED.load(Ordering::Relaxed)
}

static NOOP_ACCEPTED: AtomicBool = AtomicBool::new(true);

/// Sets whether `force_merge` and `index_priority` are accepted in a policy.
pub fn set_noop_accepted(on: bool) {
    NOOP_ACCEPTED.store(on, Ordering::Relaxed);
}

/// Whether `force_merge` and `index_priority` are accepted in a policy.
#[must_use]
pub fn noop_accepted() -> bool {
    NOOP_ACCEPTED.load(Ordering::Relaxed)
}

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ISM_NOOP_ACTIONS.setting(),
    ISM_CLOSE_OPEN.setting(),
    ISM_ENABLED.setting(),
    ISM_HISTORY.setting(),
    ISM_ACTION_TIMEOUT_MS.setting(),
];
