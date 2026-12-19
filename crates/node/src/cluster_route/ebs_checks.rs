//! The checks an update touching node-disk (`ebs`) storage passes: the
//! copy cap and zones the switch needs, and every member serving `ebs`
//! indices before the switch turns on.

use oss_coordinator::cluster::settings::Setting;

use super::is_awareness;

/// Whether an update naming `key` is judged by [`check_ebs_shape`]: the
/// switch, the copy cap, the zone count or an awareness setting the zones
/// are read from.
pub(super) fn names_ebs_shape(key: &str) -> bool {
    use crate::copies_setting::{MAX_COPIES, MIN_ZONES, STORAGE_EBS_ENABLED};
    [STORAGE_EBS_ENABLED.key(), MAX_COPIES.key(), MIN_ZONES.key()].contains(&key)
        || is_awareness(key)
}

/// Refuses a register, as an update leaves it, that has
/// `serverless.storage.ebs.enabled` on under a shape (as the copy gates
/// read it) whose cap or zones are under an `ebs` index's floor: the cap
/// would cut its copies, and its copies could share a zone.
pub(super) fn check_ebs_shape(merged: &dyn oss_types::settings::Source) -> Result<(), String> {
    use crate::copies_setting::{EBS_MIN_COPIES, MIN_ZONES, STORAGE_EBS_ENABLED};
    if STORAGE_EBS_ENABLED.get(merged) != Ok(true) {
        return Ok(());
    }
    let shape = crate::copy_gate::Shape::read(merged);
    // A refused zone count leaves the gate at the setting's default.
    let default_zones = usize::try_from(MIN_ZONES.default()).unwrap_or(0);
    let zones = shape.zones.unwrap_or(default_zones);
    if shape.cap < EBS_MIN_COPIES || zones < EBS_MIN_COPIES {
        // ALLOC: refusal path; one message.
        return Err(format!(
            "copies are cut to [{}] in [{zones}] zones while {} is true: an ebs index keeps at \
             least {EBS_MIN_COPIES} copies in {EBS_MIN_COPIES} zones (serverless.copies.max, \
             serverless.copies.min_zones, cluster.routing.allocation.awareness.force)",
            shape.cap,
            STORAGE_EBS_ENABLED.key()
        ));
    }
    Ok(())
}

/// Why an update turning `serverless.storage.ebs.enabled` on is refused:
/// a member `fleet` last saw does not serve `ebs` indices. `None` for any
/// other update.
pub(super) fn ebs_switch_refusal(
    settings: &[Setting],
    fleet: &crate::writer::LiveLeases,
) -> Option<String> {
    let switch = &crate::copies_setting::STORAGE_EBS_ENABLED;
    let on = settings
        .iter()
        .filter(|(k, _)| k == switch.key())
        .any(|(_, v)| {
            v.as_deref()
                .is_some_and(|v| switch.parse(v.trim()) == Ok(true))
        });
    let why = on.then(|| fleet.lacking_ebs()).flatten()?;
    // ALLOC: refusal path; one message.
    Some(format!("{} cannot be turned on: {why}", switch.key()))
}

/// Why `settings` may not turn `serverless.storage.ebs.enabled` off (or
/// reset it) on a cluster where every index is `ebs`
/// (`serverless.state.shards.backend: group`), or `None`.
pub(super) fn ebs_off_refusal(settings: &[Setting]) -> Option<String> {
    let switch = &crate::copies_setting::STORAGE_EBS_ENABLED;
    let off = settings
        .iter()
        .filter(|(k, _)| k == switch.key())
        .any(|(_, v)| {
            v.as_deref()
                .is_none_or(|v| switch.parse(v.trim()) != Ok(true))
        });
    // ALLOC: refusal path; one message.
    off.then(|| {
        format!(
            "{} cannot be turned off: this cluster keeps every index on node disks \
             (serverless.state.shards.backend [group])",
            switch.key()
        )
    })
}
