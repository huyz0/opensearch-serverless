//! The rules a write of the cluster settings must keep, judged against the
//! value it replaces.

use super::{Origins, SLOTS, SlotMap, check_cluster_id};

/// The three settings as a register holds them; `None` is unset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClusterValues<'a> {
    /// [`super::SELF_KEY`].
    pub this: Option<&'a str>,
    /// [`super::ORIGINS_KEY`].
    pub origins: Option<&'a str>,
    /// [`super::SLOTS_KEY`].
    pub slots: Option<&'a str>,
}

/// Whether `after` may replace `before` in one register: `self` is set
/// once; a map is never removed, its separator never changes, and a changed
/// map raises the epoch and gives each slot only to its old owner or its
/// old target; the map names only clusters with an origin, and is set only
/// beside a `self` that has one. A first map may give any slot to any
/// cluster it names.
///
/// # Errors
///
/// The first rule broken, in words.
pub fn judge(before: ClusterValues<'_>, after: ClusterValues<'_>) -> Result<(), String> {
    if let Some(was) = before.this
        && after.this != Some(was)
    {
        // ALLOC: error path; the refusal's words.
        return Err(format!("[{}] is set once: it is [{was}]", super::SELF_KEY));
    }
    if let Some(this) = after.this {
        check_cluster_id(this)?;
    }
    let origins = after.origins.map(Origins::parse).transpose()?;
    let Some(text) = after.slots else {
        if before.slots.is_some() {
            // ALLOC: error path; the refusal's words.
            return Err(format!("[{}] is never removed once set", super::SLOTS_KEY));
        }
        return Ok(());
    };
    let map = SlotMap::parse(text)?;
    let has_origin = |id: &str| origins.as_ref().and_then(|o| o.get(id)).is_some();
    match after.this {
        Some(this) if has_origin(this) => {}
        _ => {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "[{}] is set only once [{}] names this cluster and [{}] gives it an origin",
                super::SLOTS_KEY,
                super::SELF_KEY,
                super::ORIGINS_KEY
            ));
        }
    }
    if let Some(id) = map.clusters().find(|id| !has_origin(id)) {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "the slot map names cluster [{id}], which [{}] gives no origin",
            super::ORIGINS_KEY
        ));
    }
    // A value already held that no longer reads judges as no map at all.
    let old = before
        .slots
        .filter(|old| *old != text)
        .and_then(|old| SlotMap::parse(old).ok());
    if let Some(old) = old {
        moves_kept(&old, &map)?;
    }
    Ok(())
}

/// The rules a changed map keeps against `old`.
fn moves_kept(old: &SlotMap, new: &SlotMap) -> Result<(), String> {
    if new.epoch() <= old.epoch() {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "a changed slot map must raise its epoch past {}",
            old.epoch()
        ));
    }
    if new.separator() != old.separator() {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "the slot map's separator is [{}] and never changes",
            old.separator()
        ));
    }
    for slot in 0..SLOTS {
        let (Some(was), Some(now)) = (old.place(slot), new.place(slot)) else {
            continue;
        };
        if now.owner != was.owner && Some(now.owner) != was.target {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "slot {slot} goes from [{}] to [{}] without moving there first",
                was.owner, now.owner
            ));
        }
    }
    Ok(())
}
