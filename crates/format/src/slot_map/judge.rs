//! The rules a write of the cluster settings must keep, judged against the
//! value it replaces.

use super::{
    Origins, Placement, SLOTS, SLOTS_KEY, SlotMap, check_cluster_id, check_separator, parse_epoch,
};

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
/// old target, a move ending before another starts; a move ends at its
/// target only once frozen, is frozen only while it already moves to that
/// target, and a frozen move thaws before it ends back at its owner; a slot changing owner
/// says when, no earlier than any gained time the old map holds, and one
/// keeping its owner keeps its gained time or drops it; the map names only
/// clusters with an origin, and is set only beside a `self` that has one. A first map may give any slot to any
/// cluster it names, and so may a map replacing a held one that no longer
/// reads, keeping what still reads of its epoch and separator.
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
        // ALLOC: error path; the refusal's words.
        check_cluster_id(this).map_err(|e| format!("[{}]: {e}", super::SELF_KEY))?;
    }
    let origins = after
        .origins
        .map(Origins::parse)
        .transpose()
        // ALLOC: error path; the refusal's words.
        .map_err(|e| format!("[{}]: {e}", super::ORIGINS_KEY))?;
    let Some(text) = after.slots else {
        if before.slots.is_some() {
            // ALLOC: error path; the refusal's words.
            return Err(format!("[{}] is never removed once set", super::SLOTS_KEY));
        }
        return Ok(());
    };
    // ALLOC: error path; the refusal's words.
    let map = SlotMap::parse(text).map_err(|e| format!("[{SLOTS_KEY}]: {e}"))?;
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
            "[{SLOTS_KEY}]: the slot map names cluster [{id}], which [{}] gives no origin",
            super::ORIGINS_KEY
        ));
    }
    let Some(old_text) = before.slots.filter(|old| *old != text) else {
        return Ok(());
    };
    match SlotMap::parse(old_text) {
        Ok(old) => moves_kept(&old, &map),
        // A held value that no longer reads may be replaced, so a broken
        // register can be mended: still raising its epoch and keeping its
        // separator where those still read.
        Err(_) => {
            let mut fields = old_text.split(';');
            let epoch = fields.next().and_then(|e| parse_epoch(e).ok());
            let separator = fields.next().filter(|s| check_separator(s).is_ok());
            ordered(epoch, separator, &map)
        }
    }
}

/// The rules a changed map keeps against `old`.
fn moves_kept(old: &SlotMap, new: &SlotMap) -> Result<(), String> {
    ordered(Some(old.epoch()), Some(old.separator()), new)?;
    let latest = old.latest_gained().unwrap_or(0);
    for slot in 0..SLOTS {
        let (Some(was), Some(now)) = (old.place(slot), new.place(slot)) else {
            continue;
        };
        let finished_and_restarted = Some(now.owner) == was.target && now.target.is_some();
        if (now.owner != was.owner && Some(now.owner) != was.target) || finished_and_restarted {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "[{SLOTS_KEY}]: slot {slot} goes from [{}] to [{}] without moving there first",
                was.owner, now.owner
            ));
        }
        frozen_kept(slot, was, now)?;
        if now.owner != was.owner && now.gained_ms.is_none_or(|g| g < latest) {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "[{SLOTS_KEY}]: slot {slot} goes to [{}] and must say when, @<millis> no earlier than {latest}",
                now.owner
            ));
        }
        if now.owner == was.owner && now.gained_ms.is_some() && now.gained_ms != was.gained_ms {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "[{SLOTS_KEY}]: slot {slot} stays with [{}] and keeps its gained time or drops it",
                now.owner
            ));
        }
        if now.owner == was.owner
            && let (Some(was_to), Some(now_to)) = (was.target, now.target)
            && was_to != now_to
        {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "[{SLOTS_KEY}]: slot {slot} moves to [{was_to}]: a move ends at its target or back at [{}] before another starts",
                was.owner
            ));
        }
    }
    Ok(())
}

/// A move ends at its target only from frozen, freezes only a move already
/// under way to the same target, and goes back to its owner only thawed.
fn frozen_kept(slot: u16, was: Placement<'_>, now: Placement<'_>) -> Result<(), String> {
    if now.owner != was.owner && !was.frozen {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "[{SLOTS_KEY}]: slot {slot} goes to [{}] before its move is frozen ([{}]>[{}]!)",
            now.owner, was.owner, now.owner
        ));
    }
    if now.frozen && (now.owner != was.owner || now.target != was.target) {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "[{SLOTS_KEY}]: slot {slot} is frozen only while it already moves to [{}]",
            now.target.unwrap_or_default()
        ));
    }
    if was.frozen && now.owner == was.owner && now.target.is_none() {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "[{SLOTS_KEY}]: slot {slot} is frozen: it thaws ([{}]>[{}]) before it goes back to [{}]",
            was.owner,
            was.target.unwrap_or_default(),
            was.owner
        ));
    }
    Ok(())
}

/// The epoch rises past `epoch` and the separator stays `separator`.
fn ordered(epoch: Option<u64>, separator: Option<&str>, new: &SlotMap) -> Result<(), String> {
    if let Some(epoch) = epoch
        && new.epoch() <= epoch
    {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "[{SLOTS_KEY}]: a changed slot map must raise its epoch past {epoch}"
        ));
    }
    if let Some(separator) = separator
        && new.separator() != separator
    {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "[{SLOTS_KEY}]: the slot map's separator is [{separator}] and never changes"
        ));
    }
    Ok(())
}
