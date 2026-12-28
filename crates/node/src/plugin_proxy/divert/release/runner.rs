//! The runner of a release: the steps from a recorded release to this
//! cluster's write-blocked catalog entry, each behind a renewal of the
//! release's record, then the last steps in `end`, and the give-up that
//! undoes them up to Java's delete.
//!
//! A runner whose claim lapsed may still act. So: a copy stops once its
//! claim ran out; a give-up lifts Java's write block and clears the mark
//! before it reclaims anything, so a late create's check fails; a create
//! that landed is found by uuid and never reclaimed; and shards an
//! earlier, dead release left are reclaimed before the mark is set. A
//! runner paused past all of that (between two requests) is not fenced:
//! its one in-flight request may still land.
//!
//! A resize of the index needs a user write block, which the plan
//! refuses, so a resize in progress is refused before anything changes.

use std::cell::RefCell;

use oss_coordinator::indices::create::CreateRequest;
use oss_meta::CreateCheck;

use super::check::ReleaseOf;
use super::end::{self, Done};
use super::java_index::JavaIndex;
use super::plan::{Stage, plan};
pub use super::ports::{Java, Local, Ports, Primary, RECORD_KEY, RELEASE_MARK};
use super::record::{Held, Lost, Record, Step, begin};

/// How a run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Released: this cluster's catalog holds the index, its block lifted,
    /// Java holds it no more, and the record is deleted; what else was
    /// found is said.
    Released(Option<String>),
    /// Java's index was deleted by someone else before the release deleted
    /// it: this cluster's copy is removed and the record deleted.
    DeletedInJava,
    /// The release gave up for the reason given: Java's index is unblocked
    /// and unmarked, what was copied is reclaimed and the record deleted.
    GaveUp(String),
    /// Another runner moved the record: this one stopped.
    Lost,
    /// A step failed in a way that may pass later; the record is kept for
    /// a takeover.
    Stuck(String),
}

/// Checks a release of `name` before anything changes and records it:
/// every refusal is found at once. `runner` names this node and process,
/// `id` the release, `stock_base` where it reads from.
///
/// # Errors
///
/// The refusals found, or the release already recorded.
pub fn start(
    ports: &Ports<'_>,
    name: &str,
    (runner, id, stock_base): (&str, &str, &str),
) -> Result<Held, String> {
    let java = ports
        .java
        .look()?
        .ok_or_else(|| format!("the stock cluster holds no index [{name}]"))?;
    // ALLOC: the reasons of one refused release.
    let mut refused = Vec::new();
    let request = ports
        .local
        .record(stock_base, java.setting(RECORD_KEY))
        .map_err(|e| refused.push(e))
        .ok()
        .and_then(|record| {
            plan(name, &java, &record, Stage::BeforeBlock)
                .map_err(|r| refused.extend(r.0))
                .ok()
        });
    match ports.java.refusals() {
        Ok(found) => refused.extend(found),
        Err(e) => refused.push(e),
    }
    match ports.java.primaries() {
        Ok(primaries)
            if usize::try_from(java.shards).is_ok_and(|n| n == primaries.len())
                && primaries.iter().all(|p| p.started) => {}
        Ok(_) => refused.push(format!("[{name}] has a primary not started")),
        Err(e) => refused.push(e),
    }
    match ports.local.holds(name) {
        Ok(None) => {}
        Ok(Some(_)) => refused.push(format!("[{name}] is already in this cluster's catalog")),
        Err(e) => refused.push(e),
    }
    if let Some(request) = request
        && let Err(e) = ports
            .local
            .create(name, request, &java.uuid, &NoCheck, true)
    {
        refused.push(e);
    }
    if !refused.is_empty() {
        return Err(refused.join("; "));
    }
    let started = (ports.now)();
    begin(
        ports.store,
        ports.base,
        Record {
            name: name.to_owned(),
            uuid: java.uuid,
            id: id.to_owned(),
            stock_base: stock_base.to_owned(),
            versions: None,
            step: Step::Planned,
            landed: 0,
            runner: runner.to_owned(),
            takeovers: 0,
            started_millis: started,
            expires_millis: ports.until(),
            reason: None,
            stuck: None,
        },
    )?
    .ok_or_else(|| format!("a release of [{name}] is already recorded"))
}

/// The check a dry create is given: a dry create asks none.
struct NoCheck;

impl CreateCheck for NoCheck {
    fn check(&self, _name: &str) -> Result<(), oss_meta::MetaError> {
        Err(oss_meta::MetaError::Refused {
            status: 500,
            kind: "illegal_state_exception",
            reason: "a dry create asks no check".to_owned(),
        })
    }
}

/// What a step ended in.
pub(super) enum Fault {
    /// Give the release up for this reason.
    GiveUp(String),
    /// The record moved: stop.
    Lost,
    /// Keep the record for a takeover.
    Stuck(String),
}

impl From<Lost> for Fault {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::Moved => Fault::Lost,
            Lost::Failed(e) => Fault::Stuck(e),
        }
    }
}

/// Runs the release `held` from its step to its end, or gives it up. A
/// run stopped short keeps why in the record.
pub fn run(ports: &Ports<'_>, mut held: Held) -> Ended {
    let done = match steps(ports, &mut held) {
        Ok(done) => done,
        Err(Fault::Lost) => return Ended::Lost,
        Err(Fault::Stuck(e)) => {
            if let Err(Lost::Moved) = held.stuck(ports.store, ports.base, &e) {
                return Ended::Lost;
            }
            return Ended::Stuck(e);
        }
        Err(Fault::GiveUp(why)) => return super::give_up::give_up(ports, held, &why),
    };
    match held.finish(ports.store, ports.base) {
        Ok(()) => match done {
            Done::Released(note) => Ended::Released(note),
            Done::DeletedInJava => Ended::DeletedInJava,
        },
        Err(Lost::Moved) => Ended::Lost,
        Err(Lost::Failed(e)) => Ended::Stuck(format!("deleting the record failed: {e}")),
    }
}

fn steps(ports: &Ports<'_>, held: &mut Held) -> Result<Done, Fault> {
    let name = held.record.name.clone();
    let mark = format!("{}:{}", held.record.uuid, held.record.id);
    loop {
        match held.record.step {
            Step::Planned => {
                // Renewed before Java is changed, so a runner that lost the
                // record changes nothing.
                held.renew(ports.store, ports.base, (Step::Planned, 0), ports.until())?;
                let java = same(ports, held)?;
                super::give_up::reclaim_left_over(ports, held, java.shards)?;
                ports.java.mark(Some(&mark)).map_err(Fault::GiveUp)?;
                held.renew(ports.store, ports.base, (Step::Marked, 0), ports.until())?;
            }
            Step::Marked => {
                held.renew(ports.store, ports.base, (Step::Marked, 0), ports.until())?;
                // A block found here may be a user's, set unverified, or the
                // release's own before its renewal was lost: Java skips an
                // index already blocked, so lift it and block again.
                if same(ports, held)?.write_block {
                    ports.java.unblock().map_err(Fault::GiveUp)?;
                }
                ports.java.block().map_err(Fault::GiveUp)?;
                let (java, _) = blocked(ports, held)?;
                held.plan(ports.store, ports.base, java.versions, ports.until())?;
                held.renew(ports.store, ports.base, (Step::Blocked, 0), ports.until())?;
            }
            Step::Blocked => copy(ports, held)?,
            Step::Copied => {
                // A create whose renewal was lost landed: it wins over any
                // later change in Java.
                if let Some(uuid) = ports.local.holds(&name).map_err(Fault::Stuck)? {
                    if uuid != held.record.uuid {
                        return Err(Fault::GiveUp(format!(
                            "[{name}] in this cluster's catalog is [{uuid}], not the released [{}]",
                            held.record.uuid
                        )));
                    }
                    let landed = held.record.landed;
                    held.renew(
                        ports.store,
                        ports.base,
                        (Step::Created, landed),
                        ports.until(),
                    )?;
                    continue;
                }
                let (java, request) = blocked(ports, held)?;
                if Some(java.versions) != held.record.versions {
                    return Err(Fault::GiveUp(format!(
                        "[{name}] changed its mapping, settings or aliases in the stock cluster during the release"
                    )));
                }
                let look = ports.java;
                let check = ReleaseOf::new(&name, &java, Box::new(move || look.look()));
                ports
                    .local
                    .create(&name, request, &java.uuid, &check, false)
                    .map_err(Fault::GiveUp)?;
                held.renew(
                    ports.store,
                    ports.base,
                    (Step::Created, java.shards),
                    ports.until(),
                )?;
            }
            Step::Created => {
                if let Some(done) = end::before_delete(ports, held)? {
                    return Ok(done);
                }
            }
            Step::Deleting => end::delete(ports, held)?,
            Step::Holding => end::hold(ports, held)?,
            Step::Unfencing => return end::unfence(ports, held),
            Step::GivingUp => {
                let why = held.record.reason.clone().unwrap_or_default();
                return Err(Fault::GiveUp(why));
            }
        }
    }
}

/// Java's index, checked to be the released one.
fn same(ports: &Ports<'_>, held: &Held) -> Result<JavaIndex, Fault> {
    let record = &held.record;
    let name = &record.name;
    let java = ports
        .java
        .look()
        .map_err(Fault::Stuck)?
        .ok_or_else(|| Fault::GiveUp(format!("the stock cluster no longer holds [{name}]")))?;
    if java.uuid != record.uuid {
        return Err(Fault::GiveUp(format!(
            "[{name}] in the stock cluster is now [{}], not the released [{}]",
            java.uuid, record.uuid
        )));
    }
    Ok(java)
}

/// Java's index, checked to be the released one, blocked, and planned as
/// blocked.
fn blocked(ports: &Ports<'_>, held: &Held) -> Result<(JavaIndex, CreateRequest), Fault> {
    let java = same(ports, held)?;
    let record = &held.record;
    let name = &record.name;
    if !java.write_block {
        return Err(Fault::GiveUp(format!(
            "[{name}] in the stock cluster lost its write block"
        )));
    }
    let settings = ports
        .local
        .record(&record.stock_base, java.setting(RECORD_KEY))
        .map_err(Fault::Stuck)?;
    let request =
        plan(name, &java, &settings, Stage::Blocked).map_err(|r| Fault::GiveUp(r.to_string()))?;
    Ok((java, request))
}

/// Copies every shard not yet landed, renewing before each and stopping a
/// copy once its claim ran out, then moves the release to
/// [`Step::Copied`], the claim renewed while a copy runs. A shard the
/// stock base never published passes only
/// when its started primary counts no documents.
fn copy(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    let (java, _) = blocked(ports, held)?;
    let primaries = ports.java.primaries().map_err(Fault::Stuck)?;
    let name = held.record.name.clone();
    if usize::try_from(java.shards).ok() != Some(primaries.len()) {
        return Err(Fault::Stuck(format!(
            "the stock cluster lists {} primaries of [{name}], not {}",
            primaries.len(),
            java.shards
        )));
    }
    let (uuid, stock_base) = (held.record.uuid.clone(), held.record.stock_base.clone());
    for shard in held.record.landed..java.shards {
        held.renew(
            ports.store,
            ports.base,
            (Step::Blocked, shard),
            ports.until(),
        )?;
        let landed = {
            let claim = RefCell::new((&mut *held, None::<Lost>));
            let cancel = || renew_while_copying(ports, &claim, shard);
            let landed = ports
                .local
                .copy(&stock_base, (&name, &uuid, shard), &cancel);
            if let Some(lost) = claim.into_inner().1 {
                return Err(lost.into());
            }
            landed.map_err(Fault::Stuck)?
        };
        let primary = primaries.get(usize::try_from(shard).unwrap_or(usize::MAX));
        match primary {
            _ if landed => {}
            Some(Primary {
                started: true,
                docs: Some(0),
            }) => {}
            Some(Primary {
                started: true,
                docs: Some(docs),
            }) => {
                return Err(Fault::GiveUp(format!(
                    "shard [{shard}] of [{name}] holds {docs} documents in the stock cluster but the stock base [{stock_base}] never published it"
                )));
            }
            _ => {
                return Err(Fault::Stuck(format!(
                    "shard [{shard}] of [{name}] was never published and the stock cluster does not count its documents now"
                )));
            }
        }
    }
    held.renew(
        ports.store,
        ports.base,
        (Step::Copied, java.shards),
        ports.until(),
    )?;
    Ok(())
}

/// Asked before each file a copy writes: whether to stop. Renews the
/// claim, one conditional PUT, once less than half of it is left, so a
/// shard longer to copy than a claim still lands; stops once the claim ran
/// out or a renewal failed, keeping why.
fn renew_while_copying(
    ports: &Ports<'_>,
    claim: &RefCell<(&mut Held, Option<Lost>)>,
    shard: u32,
) -> bool {
    let mut claim = claim.borrow_mut();
    let (held, lost) = &mut *claim;
    if lost.is_some() {
        return true;
    }
    let left = held.left((ports.now)());
    if left == 0 {
        return true;
    }
    if left < ports.claim_millis / 2
        && let Err(e) = held.renew(
            ports.store,
            ports.base,
            (Step::Blocked, shard),
            ports.until(),
        )
    {
        *lost = Some(e);
        return true;
    }
    false
}

#[cfg(test)]
#[path = "runner_fakes.rs"]
mod fakes;

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "end_tests.rs"]
mod end_tests;
