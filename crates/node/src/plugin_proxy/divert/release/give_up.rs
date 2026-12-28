//! Giving a release up, and reclaiming what an earlier, dead release of
//! the same index left before a new one copies anything.
//!
//! A give-up, refused once Java's index is being deleted, first deletes
//! this cluster's write-blocked copy while Java still holds the released
//! index, then lifts Java's write block and clears the mark while the
//! index carries this release's mark: both move Java's settings version,
//! so a late create by a runner whose claim lapsed fails its check, and a
//! copy one made before is deleted again. A copy the catalog holds while
//! Java holds no released index is never reclaimed. Shards are reclaimed one at a time,
//! the record renewed before each.

use super::ports::{Ports, RELEASE_MARK};
use super::record::{Held, Lost, Step};
use super::runner::{Ended, Fault};

/// Gives the release up for `why`: records it, unblocks and unmarks Java's
/// index, reclaims the copy and deletes the record. A failure keeps the
/// record, giving up, for a takeover to finish.
pub(super) fn give_up(ports: &Ports<'_>, mut held: Held, why: &str) -> Ended {
    if held.record.step != Step::GivingUp
        && let Err(lost) = held.give_up(ports.store, ports.base, why, ports.until())
    {
        return match lost {
            Lost::Moved => Ended::Lost,
            Lost::Failed(e) => Ended::Stuck(format!("{why}; giving up failed: {e}")),
        };
    }
    match undo(ports, &mut held) {
        Ok(()) => match held.finish(ports.store, ports.base) {
            Ok(()) => Ended::GaveUp(why.to_owned()),
            Err(Lost::Moved) => Ended::Lost,
            Err(Lost::Failed(e)) => Ended::Stuck(format!("{why}; deleting the record failed: {e}")),
        },
        Err(Fault::Lost) => Ended::Lost,
        Err(Fault::Stuck(e) | Fault::GiveUp(e)) => {
            let why = format!("{why}; {e}");
            match held.stuck(ports.store, ports.base, &why) {
                Err(Lost::Moved) => Ended::Lost,
                _ => Ended::Stuck(why),
            }
        }
    }
}

fn undo(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    let record = held.record.clone();
    let mark = format!("{}:{}", record.uuid, record.id);
    let java = ports
        .java
        .look()
        .map_err(|e| Fault::Stuck(format!("the stock cluster could not be asked: {e}")))?
        .filter(|java| java.uuid == record.uuid);
    // After the create, this cluster's copy, still write-blocked, goes
    // first while Java holds the index; once more after Java is unblocked,
    // for a late create that landed in between. Its delete reclaims its
    // shards; the fence the release may have put goes too.
    if java.is_some() {
        remove_copy(ports, held)?;
    }
    // The block is this release's once its mark is there, or once it was
    // planned as blocked: the mark is cleared after the create.
    if let Some(java) = &java {
        let marked = java.setting(RELEASE_MARK) == Some(mark.as_str());
        if java.write_block && (marked || record.versions.is_some()) {
            ports
                .java
                .unblock()
                .map_err(|e| Fault::Stuck(format!("lifting the write block failed: {e}")))?;
        }
        if marked {
            ports
                .java
                .mark(None)
                .map_err(|e| Fault::Stuck(format!("clearing the mark failed: {e}")))?;
        }
    }
    if java.is_some() {
        remove_copy(ports, held)?;
        ports
            .java
            .unfence(&super::end::fence_id(held))
            .map_err(|e| Fault::Stuck(format!("removing the fence failed: {e}")))?;
    }
    match ports.local.holds(&record.name) {
        Ok(Some(uuid)) if uuid == record.uuid => {
            return Err(Fault::Stuck(format!(
                "[{}] is in this cluster's catalog, so its copy is kept",
                record.name
            )));
        }
        Ok(_) => {}
        Err(e) => return Err(Fault::Stuck(format!("the catalog could not be read: {e}"))),
    }
    // While copying, the shard after those landed may hold a part.
    let shards = java.map_or_else(|| record.landed.saturating_add(1), |java| java.shards);
    reclaim(ports, held, Step::GivingUp, shards)
}

/// Deletes this cluster's copy of the released index, when the catalog
/// holds it, renewing first.
fn remove_copy(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    let (name, uuid) = (held.record.name.clone(), held.record.uuid.clone());
    if ports.local.holds(&name).map_err(Fault::Stuck)?.as_deref() != Some(uuid.as_str()) {
        return Ok(());
    }
    let landed = held.record.landed;
    held.renew(
        ports.store,
        ports.base,
        (Step::GivingUp, landed),
        ports.until(),
    )?;
    let removed = ports
        .local
        .remove(&name, &uuid)
        .map_err(|e| Fault::Stuck(format!("removing this cluster's copy failed: {e}")))?;
    // A copy whose block was lifted takes writes: Java stays blocked.
    if !removed && ports.local.holds(&name).map_err(Fault::Stuck)?.as_deref() == Some(&uuid) {
        return Err(Fault::Stuck(format!(
            "[{name}] in this cluster's catalog is no longer write-blocked, so Java's index stays blocked"
        )));
    }
    Ok(())
}

/// Reclaims shards an earlier release of this index left, before this one
/// marks anything: one read a shard to look, and the reclaim only when one
/// is there.
pub(super) fn reclaim_left_over(
    ports: &Ports<'_>,
    held: &mut Held,
    shards: u32,
) -> Result<(), Fault> {
    let record = &held.record;
    let left = ports
        .local
        .left_over(&record.name, &record.uuid, shards)
        .map_err(Fault::Stuck)?;
    if left {
        reclaim(ports, held, Step::Planned, shards)?;
    }
    Ok(())
}

fn reclaim(ports: &Ports<'_>, held: &mut Held, step: Step, shards: u32) -> Result<(), Fault> {
    let (name, uuid) = (held.record.name.clone(), held.record.uuid.clone());
    let landed = held.record.landed;
    for shard in 0..shards {
        held.renew(ports.store, ports.base, (step, landed), ports.until())?;
        ports
            .local
            .reclaim((&name, &uuid, shard))
            .map_err(|e| Fault::Stuck(format!("reclaiming shard [{shard}] failed: {e}")))?;
    }
    Ok(())
}
