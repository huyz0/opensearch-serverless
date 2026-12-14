//! The settings of a snapshot take of an `ebs` index
//! (docs/specs/ebs-snapshots): whether a take may copy such an index's
//! segment blobs into the bucket from the nodes holding them, and how many
//! bytes one take may put. Both dynamic, followed from the cluster
//! register.

use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting};

/// `serverless.snapshots.take.ebs.enabled`: whether a take may name an
/// `ebs` index; off answers 501 and makes no request, as before.
pub const TAKE_EBS_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.take.ebs.enabled",
    false,
    Scope::Node,
    "Whether a snapshot take may name an index whose segments are on node disks (ebs): its blobs are copied into the bucket from the nodes holding them, once each.",
)
.dynamic();

/// `serverless.snapshots.take.ebs.max_upload_bytes`: the most segment
/// bytes one take puts in the bucket for `ebs` indices (64 GiB); a take
/// that would put more is refused 501 before its next PUT.
pub const TAKE_EBS_MAX_UPLOAD_BYTES: LongSetting = LongSetting::new(
    "serverless.snapshots.take.ebs.max_upload_bytes",
    64 << 30,
    0,
    1 << 50,
    Scope::Node,
    "The most segment bytes one snapshot take copies into the bucket for indices on node disks.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    TAKE_EBS_ENABLED.setting(),
    TAKE_EBS_MAX_UPLOAD_BYTES.setting(),
];
