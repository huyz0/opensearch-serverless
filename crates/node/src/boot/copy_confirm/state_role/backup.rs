//! The state role's backup store and the restore at a first boot.

use super::*;

/// The backup store the settings name, with the backup's own credentials or
/// else the node's S3 ones.
pub(super) fn backup_target(
    state: &StateConfig,
    config: &NodeConfig,
) -> Result<Option<crate::state_role::BackupTarget>, String> {
    let Some(target) = &state.resolved.backup.target else {
        return Ok(None);
    };
    let credentials = match (&state.resolved.backup.credentials, &config.store) {
        (Some(c), _) => c.clone(),
        (
            None,
            crate::boot::StoreChoice::S3 {
                access_key,
                secret_key,
                ..
            },
        ) => oss_blob::Credentials::new(access_key, secret_key),
        (None, _) => oss_blob::Credentials::new("", ""),
    };
    crate::state_role::BackupTarget::open(target, credentials).map(Some)
}

/// Restores the state role from the named backup set when this voter has
/// neither completed a boot nor a restore (ADR 0910 B4); a voter that has
/// ignores the setting, and a joiner refuses it.
pub(super) fn restore_first(state: &StateConfig, config: &NodeConfig) -> Result<(), String> {
    let Some(set) = state.resolved.backup.restore_set else {
        return Ok(());
    };
    if state.joiner {
        return Err("a joiner does not restore: it takes its groups from the members".to_owned());
    }
    if marker_of(&state.dir).exists() || crate::state_role::restored_marker(&state.dir).exists() {
        oss_obs::info!(
            "state restore setting ignored: this voter has booted before",
            set = set
        );
        return Ok(());
    }
    let target = backup_target(state, config)?.ok_or("a restore needs a backup store")?;
    let voters: Vec<NodeId> = state.voters.iter().map(|(id, _)| *id).collect();
    let done = crate::state_role::restore(
        &target,
        set,
        &state.dir,
        state.me,
        &voters,
        state.resolved.config.max_bytes,
    )?;
    oss_obs::info!(
        "state role restored from a backup set",
        set = done.set,
        groups = done.groups.len()
    );
    Ok(())
}
