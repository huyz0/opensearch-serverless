//! A release's last steps, from this cluster's write-blocked create to the
//! end: wait until every route node sends the name's writes here, fence
//! Java's name, delete Java's index, lift this cluster's block, hold the
//! fence while a write forwarded earlier may still reach Java, then remove
//! it (ADR 0218 section 9; spec `docs/specs/unlisted-indices`).
//!
//! The fence is a template that has Java create any index of the name
//! write-blocked, so a late forwarded write that would auto-create the
//! name is refused. Java's index is deleted only right after a renewal of
//! the record and a look that found the released one still blocked as
//! planned; from [`Step::Deleting`] on the release only finishes. Both waits run on the runner's own
//! clock, and a takeover waits again from the start.

use super::java_index::JavaIndex;
use super::ports::Ports;
use super::record::{Held, Step};
use super::runner::Fault;

/// Writes Java's mapping and aliases versions (not settings: clearing the
/// mark moves that) must still match from the plan for Java's index to be
/// deleted.
const MAPPING: usize = 0;
const ALIASES: usize = 2;

/// How a release's last steps ended.
pub(super) enum Done {
    /// Released: this cluster holds the index and Java holds none; what
    /// else was found is said.
    Released(Option<String>),
    /// Java's index was deleted by someone else before the release deleted
    /// it: this cluster's copy is removed too.
    DeletedInJava,
}

/// The fence's template id: the name and the release, lower case as Java
/// requires.
pub(super) fn fence_id(held: &Held) -> String {
    // ALLOC: one short id a step.
    format!(
        "oss-release-{}-{}",
        held.record.name,
        held.record.id.to_ascii_lowercase()
    )
}

/// From [`Step::Created`]: clears the mark, waits, fences the name and
/// moves to [`Step::Deleting`] once Java's index is still the released
/// one, blocked, with the mapping and aliases planned.
pub(super) fn before_delete(ports: &Ports<'_>, held: &mut Held) -> Result<Option<Done>, Fault> {
    let record = held.record.clone();
    if released(ports, held)?.is_none() {
        return dropped(ports, held).map(Some);
    }
    // The copy landed and the catalog holds it: the members may collect
    // again. Clearing moves Java's settings version, so it comes after
    // the create's check.
    ports.java.mark(None).map_err(Fault::Stuck)?;
    wait(ports, held, ports.waits.before_delete)?;
    // The fence and the looks start on a whole claim.
    renew(ports, held, Step::Created)?;
    ports
        .java
        .fence(&fence_id(held), (&record.id, &record.uuid))
        .map_err(|e| Fault::Stuck(format!("the fence of [{}] was refused: {e}", record.name)))?;
    let Some(java) = released(ports, held)? else {
        return dropped(ports, held).map(Some);
    };
    if !java.write_block {
        return Err(Fault::GiveUp(format!(
            "[{}] in the stock cluster lost its write block",
            record.name
        )));
    }
    if !as_planned(held, &java) {
        return Err(Fault::GiveUp(format!(
            "[{}] changed its mapping or aliases in the stock cluster during the release",
            record.name
        )));
    }
    renew(ports, held, Step::Deleting)?;
    Ok(None)
}

/// From [`Step::Deleting`]: deletes Java's index, asked only right after a
/// renewal and a look that found the released one still blocked as
/// planned, then lifts this cluster's block and moves to
/// [`Step::Holding`]. The released uuid gone means deleted.
pub(super) fn delete(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    renew(ports, held, Step::Deleting)?;
    if let Some(java) = released(ports, held)? {
        // A client of Java itself may have lifted the block and written
        // since the release looked: those writes are not in the copy.
        if !java.write_block || !as_planned(held, &java) {
            return Err(Fault::Stuck(format!(
                "[{}] in the stock cluster lost its write block or changed since it was copied; it is not deleted",
                held.record.name
            )));
        }
        ports
            .java
            .delete()
            .map_err(|e| Fault::Stuck(format!("deleting the stock cluster's index failed: {e}")))?;
        if released(ports, held)?.is_some() {
            return Err(Fault::Stuck(format!(
                "the stock cluster still holds [{}] after its delete",
                held.record.name
            )));
        }
    }
    // Lifted here, once: a run resumed while holding leaves a block the
    // user set since in place.
    ports
        .local
        .lift(&held.record.name, &held.record.uuid)
        .map_err(|e| Fault::Stuck(format!("lifting this cluster's write block failed: {e}")))?;
    renew(ports, held, Step::Holding)
}

/// From [`Step::Holding`]: holds the fence, then moves to
/// [`Step::Unfencing`]. A takeover holds again from the start.
pub(super) fn hold(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    renew(ports, held, Step::Holding)?;
    wait(ports, held, ports.waits.fence_hold)?;
    renew(ports, held, Step::Unfencing)
}

/// From [`Step::Unfencing`]: looks for the name in Java, deleting an empty
/// index the fence made, removes the fence and looks again.
pub(super) fn unfence(ports: &Ports<'_>, held: &mut Held) -> Result<Done, Fault> {
    let record = held.record.clone();
    renew(ports, held, Step::Unfencing)?;
    // ALLOC: at most two notes of one release, each one short line.
    let mut notes = Vec::new();
    if ports
        .local
        .holds(&record.name)
        .map_err(Fault::Stuck)?
        .as_deref()
        != Some(&record.uuid)
    {
        // ALLOC: one note.
        notes.push(format!(
            "[{}] was deleted from this cluster's catalog during the release",
            record.name
        ));
    }
    let mut seen = false;
    if let Some(java) = ports.java.look().map_err(Fault::Stuck)? {
        if java.uuid == record.uuid {
            // ALLOC: error path; one message.
            notes.push(format!(
                "the stock cluster holds the released [{}] again; it is left as it is",
                record.name
            ));
            seen = true;
        } else if empty_fenced(ports, &java)? {
            // A late forwarded write auto-created it under the fence: it
            // holds nothing and takes no write.
            renew(ports, held, Step::Unfencing)?;
            ports.java.delete().map_err(Fault::Stuck)?;
        } else {
            notes.push(re_created(&record.name, &java.uuid));
            seen = true;
        }
    }
    ports.java.unfence(&fence_id(held)).map_err(|e| {
        Fault::Stuck(format!(
            "removing the fence of [{}] failed: {e}",
            record.name
        ))
    })?;
    if let Some(java) = ports.java.look().map_err(Fault::Stuck)?
        && !seen
    {
        notes.push(re_created(&record.name, &java.uuid));
    }
    Ok(Done::Released(
        (!notes.is_empty()).then(|| notes.join("; ")),
    ))
}

/// Renews the claim, moving the release to `step`.
fn renew(ports: &Ports<'_>, held: &mut Held, step: Step) -> Result<(), Fault> {
    let landed = held.record.landed;
    held.renew(ports.store, ports.base, (step, landed), ports.until())?;
    Ok(())
}

/// Whether Java's mapping and aliases versions are those planned.
fn as_planned(held: &Held, java: &JavaIndex) -> bool {
    let planned = held.record.versions.unwrap_or_default();
    java.versions[MAPPING] == planned[MAPPING] && java.versions[ALIASES] == planned[ALIASES]
}

fn re_created(name: &str, uuid: &str) -> String {
    // ALLOC: one note.
    format!("the stock cluster created [{name}] again as [{uuid}]; it is left as it is")
}

/// Java's index when it is still the released one, `None` when Java
/// holds none or another one.
fn released(ports: &Ports<'_>, held: &Held) -> Result<Option<JavaIndex>, Fault> {
    Ok(ports
        .java
        .look()
        .map_err(Fault::Stuck)?
        .filter(|java| java.uuid == held.record.uuid))
}

/// Whether Java's index of the name is one the fence made: blocked, its
/// settings never changed, every primary started and empty.
fn empty_fenced(ports: &Ports<'_>, java: &JavaIndex) -> Result<bool, Fault> {
    if !java.write_block || java.versions[1] != 1 {
        return Ok(false);
    }
    let primaries = ports.java.primaries().map_err(Fault::Stuck)?;
    Ok(
        usize::try_from(java.shards).is_ok_and(|n| n == primaries.len())
            && primaries.iter().all(|p| p.started && p.docs == Some(0)),
    )
}

/// Java's index was deleted by someone else before the release deleted
/// it: the index is deleted, so this cluster's copy goes too, and the
/// fence, if this release put one.
///
/// Renewed and looked at again first, so a runner whose claim lapsed while
/// another deleted Java's index stops here; and the copy is removed only
/// while its write block is still there, which no release past Java's
/// delete leaves.
fn dropped(ports: &Ports<'_>, held: &mut Held) -> Result<Done, Fault> {
    renew(ports, held, Step::Created)?;
    if released(ports, held)?.is_some() {
        return Err(Fault::Stuck(format!(
            "the stock cluster holds [{}] again; the release looks again",
            held.record.name
        )));
    }
    let record = &held.record;
    let removed = ports
        .local
        .remove(&record.name, &record.uuid)
        .map_err(|e| Fault::Stuck(format!("removing this cluster's copy failed: {e}")))?;
    if !removed
        && ports
            .local
            .holds(&record.name)
            .map_err(Fault::Stuck)?
            .as_deref()
            == Some(&record.uuid)
    {
        return Err(Fault::Stuck(format!(
            "[{}] in this cluster's catalog is no longer write-blocked, so it is not removed",
            record.name
        )));
    }
    ports.java.unfence(&fence_id(held)).map_err(Fault::Stuck)?;
    oss_obs::info!(
        "a release ended: the stock cluster's index was deleted first",
        index = record.name.as_str(),
        uuid = record.uuid.as_str()
    );
    Ok(Done::DeletedInJava)
}

/// Sleeps `millis` in pieces of at most a quarter claim, renewing the
/// claim at its step once less than half of it is left.
fn wait(ports: &Ports<'_>, held: &mut Held, millis: u64) -> Result<(), Fault> {
    let piece = (ports.claim_millis / 4).max(1);
    let mut left = millis;
    while left > 0 {
        if held.left((ports.now)()) < ports.claim_millis / 2 {
            let at = (held.record.step, held.record.landed);
            held.renew(ports.store, ports.base, at, ports.until())?;
        }
        let now = left.min(piece);
        (ports.sleep)(now);
        left = left.saturating_sub(now);
    }
    Ok(())
}
