//! The runner of a release: the steps from a recorded release to this
//! cluster's write-blocked catalog entry, each behind a renewal of the
//! release's record, and the give-up that undoes them.
//!
//! Java's side and this cluster's side are reached through [`Java`] and
//! [`Local`], so the steps are tested without either. Every step is safe
//! when a runner whose claim lapsed takes it too: setting or clearing the
//! mark and the write block are idempotent, a shard copy lands only if no
//! manifest is there (one already there is this uuid's, so landed), and
//! the create asks Java afresh and fails when the name is in the catalog.
//!
//! A resize of the index needs a user write block, which the plan
//! refuses, so a resize in progress is refused before anything changes.

use oss_blob::BlobStore;
use oss_coordinator::indices::create::CreateRequest;
use oss_meta::CreateCheck;

use super::check::ReleaseOf;
use super::java_index::JavaIndex;
use super::plan::{Stage, plan};
use super::record::{Held, Lost, Record, Step, begin};

/// The Java setting naming an index's settings record.
pub const RECORD_KEY: &str = "index.routing.allocation.exclude.oss_settings_record";

/// The Java setting a release in progress marks its index with.
pub const RELEASE_MARK: &str = "index.routing.allocation.exclude.oss_release";

/// One primary shard as Java shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primary {
    /// Whether it is started.
    pub started: bool,
    /// Its documents, as Java counts them.
    pub docs: u64,
}

/// What a release asks of the stock cluster, with the caller's
/// credentials.
pub trait Java: Send + Sync {
    /// The index as Java holds it now, `None` when it holds none.
    ///
    /// # Errors
    ///
    /// Java unreachable or refusing.
    fn look(&self) -> Result<Option<JavaIndex>, String>;

    /// Sets the release mark to `value`, or clears it, and waits for every
    /// node to acknowledge it.
    ///
    /// # Errors
    ///
    /// Java refusing, or answering without `acknowledged: true`.
    fn mark(&self, value: Option<&str>) -> Result<(), String>;

    /// Sets the index's verified write block (`_block/write`) and requires
    /// every shard to acknowledge it.
    ///
    /// # Errors
    ///
    /// Java refusing, or any shard not acknowledging.
    fn block(&self) -> Result<(), String>;

    /// The index's primaries in shard order.
    ///
    /// # Errors
    ///
    /// Java refusing, or an answer missing a primary.
    fn primaries(&self) -> Result<Vec<Primary>, String>;

    /// What else refuses the release: the security plugin, an index state
    /// management policy held in the plugin's own index, a snapshot of the
    /// index in progress. Empty when nothing does.
    ///
    /// # Errors
    ///
    /// Java refusing or unreachable.
    fn refusals(&self) -> Result<Vec<String>, String>;
}

/// What a release asks of this cluster.
pub trait Local {
    /// The settings record `id` from the stock base `stock_base`, empty for
    /// none.
    ///
    /// # Errors
    ///
    /// A base that is not a stock cluster's, or a record missing or
    /// unreadable.
    fn record(&self, stock_base: &str, id: Option<&str>) -> Result<Vec<(String, String)>, String>;

    /// Whether this cluster's catalog holds `name`.
    ///
    /// # Errors
    ///
    /// The catalog unreadable.
    fn holds(&self, name: &str) -> Result<bool, String>;

    /// Creates `name` as released with `uuid`, asking only `check`; a dry
    /// create writes nothing and asks nothing.
    ///
    /// # Errors
    ///
    /// Whatever the create refuses.
    fn create(
        &self,
        name: &str,
        request: CreateRequest,
        uuid: &str,
        check: &dyn CreateCheck,
        dry: bool,
    ) -> Result<(), String>;

    /// Copies shard `shard` of `name` with `uuid` from `stock_base`:
    /// whether it landed (a shard never published lands nothing). A shard
    /// whose manifest is already here landed earlier.
    ///
    /// # Errors
    ///
    /// The copy failing.
    fn copy(&self, stock_base: &str, at: (&str, &str, u32)) -> Result<bool, String>;

    /// Removes what a release copied of `name` with `uuid`.
    ///
    /// # Errors
    ///
    /// The store failing.
    fn reclaim(&self, name: &str, uuid: &str, shards: u32) -> Result<(), String>;
}

/// What a runner is given.
pub struct Ports<'a> {
    /// The stock cluster.
    pub java: &'a dyn Java,
    /// This cluster.
    pub local: &'a dyn Local,
    /// This cluster's store, holding the release's record.
    pub store: &'a dyn BlobStore,
    /// This cluster's base.
    pub base: &'a str,
    /// Milliseconds since the epoch.
    pub now: &'a dyn Fn() -> u64,
    /// How long a renewal claims the release for.
    pub claim_millis: u64,
}

impl Ports<'_> {
    fn until(&self) -> u64 {
        (self.now)().saturating_add(self.claim_millis)
    }
}

/// How a run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// This cluster's catalog holds the index, write-blocked; Java still
    /// holds it, write-blocked.
    Created,
    /// The release gave up for the reason given: what it copied is
    /// reclaimed, the mark cleared and the record deleted.
    GaveUp(String),
    /// Another runner moved the record: this one stopped.
    Lost,
    /// A step failed in a way the release cannot undo here; the record is
    /// kept for a takeover.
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
    let record = ports.local.record(stock_base, java.setting(RECORD_KEY))?;
    // ALLOC: the reasons of one refused release.
    let mut refused = Vec::new();
    let request = plan(name, &java, &record, Stage::BeforeBlock)
        .map_err(|r| refused.extend(r.0))
        .ok();
    refused.extend(ports.java.refusals()?);
    let primaries = ports.java.primaries()?;
    if primaries.len() != usize::try_from(java.shards).unwrap_or(usize::MAX)
        || primaries.iter().any(|p| !p.started)
    {
        refused.push(format!("[{name}] has a primary not started"));
    }
    if ports.local.holds(name)? {
        refused.push(format!("[{name}] is already in this cluster's catalog"));
    }
    if let Some(request) = request {
        let none = NoCheck;
        if let Err(e) = ports.local.create(name, request, &java.uuid, &none, true) {
            refused.push(e);
        }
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
enum Fault {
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

/// Runs the release `held` from its step to [`Ended::Created`], or gives
/// it up.
pub fn run(ports: &Ports<'_>, mut held: Held) -> Ended {
    match steps(ports, &mut held) {
        Ok(()) => Ended::Created,
        Err(Fault::Lost) => Ended::Lost,
        Err(Fault::Stuck(e)) => Ended::Stuck(e),
        Err(Fault::GiveUp(why)) => give_up(ports, held, &why),
    }
}

fn steps(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    let name = held.record.name.clone();
    let mark = format!("{}:{}", held.record.uuid, held.record.id);
    loop {
        let record = &held.record;
        match record.step {
            Step::Planned => {
                ports.java.mark(Some(&mark)).map_err(Fault::GiveUp)?;
                held.renew(ports.store, ports.base, (Step::Marked, 0), ports.until())?;
            }
            Step::Marked => {
                ports.java.block().map_err(Fault::GiveUp)?;
                let (java, _) = blocked(ports, held)?;
                held.plan(ports.store, ports.base, java.versions, ports.until())?;
                held.renew(ports.store, ports.base, (Step::Blocked, 0), ports.until())?;
            }
            Step::Blocked => copy(ports, held)?,
            Step::Copied => {
                let (java, request) = blocked(ports, held)?;
                if Some(java.versions) != held.record.versions {
                    return Err(Fault::GiveUp(format!(
                        "[{name}] changed its mapping, settings or aliases in the stock cluster during the release"
                    )));
                }
                // A create whose renewal was lost landed: only this release
                // creates a name Java holds.
                if ports.local.holds(&name).map_err(Fault::Stuck)? {
                    held.renew(
                        ports.store,
                        ports.base,
                        (Step::Created, java.shards),
                        ports.until(),
                    )?;
                    continue;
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
                // The copy landed and the catalog holds it: the members may
                // collect again. Clearing moves Java's settings version, so
                // it comes after the create's check.
                ports.java.mark(None).map_err(Fault::Stuck)?;
                return Ok(());
            }
            Step::Deleting => return Ok(()),
            Step::GivingUp => {
                let why = record.reason.clone().unwrap_or_default();
                return Err(Fault::GiveUp(why));
            }
        }
    }
}

/// Java's index, checked to be the released one, blocked, and planned as
/// blocked.
fn blocked(ports: &Ports<'_>, held: &Held) -> Result<(JavaIndex, CreateRequest), Fault> {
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
    if !java.write_block {
        return Err(Fault::GiveUp(format!(
            "[{name}] in the stock cluster lost its write block"
        )));
    }
    let settings = ports
        .local
        .record(&record.stock_base, java.setting(RECORD_KEY))
        .map_err(Fault::GiveUp)?;
    let request =
        plan(name, &java, &settings, Stage::Blocked).map_err(|r| Fault::GiveUp(r.to_string()))?;
    Ok((java, request))
}

/// Copies every shard not yet landed, renewing before each, then moves
/// the release to [`Step::Copied`]. A shard Java shows holding documents
/// that the stock base never published gives the release up.
fn copy(ports: &Ports<'_>, held: &mut Held) -> Result<(), Fault> {
    let (java, _) = blocked(ports, held)?;
    let primaries = ports.java.primaries().map_err(Fault::Stuck)?;
    let record = held.record.clone();
    for shard in record.landed..java.shards {
        held.renew(
            ports.store,
            ports.base,
            (Step::Blocked, shard),
            ports.until(),
        )?;
        let landed = ports
            .local
            .copy(&record.stock_base, (&record.name, &record.uuid, shard))
            .map_err(Fault::GiveUp)?;
        let docs = primaries
            .get(usize::try_from(shard).unwrap_or(usize::MAX))
            .map_or(0, |p| p.docs);
        if !landed && docs > 0 {
            return Err(Fault::GiveUp(format!(
                "shard [{shard}] of [{}] holds {docs} documents in the stock cluster but the stock base [{}] never published it",
                record.name, record.stock_base
            )));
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

/// Gives the release up: records why, reclaims what it copied, clears the
/// mark and deletes the record. A failure keeps the record, giving up,
/// for a takeover to finish.
fn give_up(ports: &Ports<'_>, mut held: Held, why: &str) -> Ended {
    if held.record.step != Step::GivingUp
        && let Err(lost) = held.give_up(ports.store, ports.base, why, ports.until())
    {
        return match lost {
            Lost::Moved => Ended::Lost,
            Lost::Failed(e) => Ended::Stuck(format!("{why}; giving up failed: {e}")),
        };
    }
    let record = &held.record;
    // Never reclaim what the catalog holds: a create landed.
    match ports.local.holds(&record.name) {
        Ok(false) => {}
        Ok(true) => {
            return Ended::Stuck(format!(
                "{why}; [{}] is in this cluster's catalog, so its copy is kept",
                record.name
            ));
        }
        Err(e) => return Ended::Stuck(format!("{why}; the catalog could not be read: {e}")),
    }
    let shards = ports
        .java
        .look()
        .ok()
        .flatten()
        .filter(|java| java.uuid == record.uuid)
        .map_or_else(
            // While copying, the shard after those landed may hold a part.
            || record.landed.saturating_add(1),
            |java| java.shards,
        );
    if let Err(e) = ports.local.reclaim(&record.name, &record.uuid, shards) {
        return Ended::Stuck(format!("{why}; reclaiming the copy failed: {e}"));
    }
    if let Err(e) = ports.java.mark(None) {
        return Ended::Stuck(format!("{why}; clearing the mark failed: {e}"));
    }
    match held.finish(ports.store, ports.base) {
        Ok(()) => Ended::GaveUp(why.to_owned()),
        Err(Lost::Moved) => Ended::Lost,
        Err(Lost::Failed(e)) => Ended::Stuck(format!("{why}; deleting the record failed: {e}")),
    }
}

#[cfg(test)]
#[path = "runner_fakes.rs"]
mod fakes;

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
