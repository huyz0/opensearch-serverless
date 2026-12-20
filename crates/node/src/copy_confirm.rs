//! The holder's side of EBS mode's copy confirmation
//! (docs/specs/ebs-copy-confirm): copy every file a writer
//! names, fsynced, record the shard in this process's holdings record,
//! and confirm only while this process still owns that record and its
//! lease is self-valid. A holder records before it confirms, so every
//! counted copy is in some holdings record.

mod activity;
mod group;
mod stats;

use std::sync::Arc;
use std::time::{Duration, Instant};

pub use activity::{Activity, InFlight};
pub use group::GroupRecord;
use oss_blob::copy::RangeSource;
use oss_cluster::holdings::HoldingsError;
use oss_cluster::pins::{CommitKey, Files};
use oss_format::check_holding_name;
use oss_transport::actions::copy_confirm::{
    CopyConfirmRequest, CopyConfirmResponse, CopyFile, MALFORMED_CONFIRM, Refusal,
};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
pub use stats::{Answers, HolderCopies};

/// Why copying a commit's files failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFailure {
    /// The disk is past its watermark.
    NoRoom,
    /// No capacity now; asking again may succeed.
    Busy,
    /// A file could not be copied.
    Failed,
    /// The request cannot publish: the register is past its generation.
    Stale,
    /// An increment over a base this node does not keep.
    NeedWhole,
    /// No source the asker named held a run (an index on node disks):
    /// nothing was read from the object store.
    NoSource,
    /// The asker's deadline passed before every file was copied.
    Expired,
}

/// Copies extents of blobs onto this node's disk and keeps them for a
/// held shard.
pub trait CopyFiles: Send + Sync {
    /// Pins `files` for shard `shard` (`index_uuid/n`, of the index named
    /// `index` when the writer said) at commit `key`, as
    /// [`Files`] says (the whole list or an increment over a base, whose
    /// extents the commit keeps too), and copies every one, returning only
    /// when each is on disk and fsynced and still kept for `key`.
    ///
    /// # Errors
    ///
    /// Why they could not be.
    fn copy(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure>;

    /// [`CopyFiles::copy`] for a drain's or a repair's ask, which may be
    /// paced behind writers' asks.
    ///
    /// # Errors
    ///
    /// As [`CopyFiles::copy`].
    fn copy_bulk(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        self.copy(shard, key, shape, files)
    }

    /// [`CopyFiles::copy`] for the writer's own copy of its commit, read
    /// from `source` (its own directory): no request. A copier that keeps
    /// no own copies refuses.
    ///
    /// # Errors
    ///
    /// As [`CopyFiles::copy`].
    fn copy_from(
        &self,
        _shard: (&str, Option<&str>),
        _key: CommitKey,
        _shape: Files,
        _files: &[CopyFile],
        _source: &dyn RangeSource,
    ) -> Result<(), CopyFailure> {
        Err(CopyFailure::Failed)
    }

    /// [`CopyFiles::copy`] for an index on node disks: every file copied
    /// from the nodes `sources` names (with the bulk class's pace when
    /// `bulk`), never from the object store, no call waiting past `until`.
    /// A copier that cannot reach them refuses.
    ///
    /// # Errors
    ///
    /// As [`CopyFiles::copy`]; [`CopyFailure::NoSource`] when no source
    /// held a run; [`CopyFailure::Expired`] when `until` passed first.
    fn copy_peers(
        &self,
        _shard: (&str, Option<&str>),
        _commit: (CommitKey, Files),
        _files: &[CopyFile],
        _sources: (&[String], bool, Option<Instant>),
    ) -> Result<(), CopyFailure> {
        Err(CopyFailure::NoSource)
    }

    /// Lets go of every set `shard` keeps below `generation`: the writer
    /// published its commit over `generation` without this node.
    ///
    /// # Errors
    ///
    /// The change could not be logged; the pins stay.
    fn release(&self, shard: &str, generation: u64) -> Result<(), CopyFailure>;

    /// Lets go of the one set `shard` keeps for commit `key`: the writer's
    /// own set for a commit it can no longer publish. Kept by default.
    ///
    /// # Errors
    ///
    /// The change could not be logged; the pins stay.
    fn drop_set(&self, _shard: &str, _key: CommitKey) -> Result<(), CopyFailure> {
        Ok(())
    }

    /// A confirmation for `shard` starts: until [`CopyFiles::end`], the
    /// shard is not shed (docs/specs/ebs-disk-shed).
    fn begin(&self, _shard: &str) {}

    /// The confirmation for `shard` is answered, after its record write.
    fn end(&self, _shard: &str) {}
}

/// Tells the copier a confirmation was answered, however it ends.
struct Answering<'a>(&'a dyn CopyFiles, &'a str);

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.0.end(self.1);
    }
}

/// What the holder knows of its own process now.
pub trait HolderState: Send + Sync {
    /// Whether this node is draining: it confirms no copies.
    fn draining(&self) -> bool;
    /// Whether this process's lease is self-valid now.
    fn self_valid(&self) -> bool;
}

/// The holder: copies, records and confirms.
pub struct Holder {
    copier: Arc<dyn CopyFiles>,
    record: Arc<GroupRecord>,
    state: Arc<dyn HolderState>,
    activity: Arc<Activity>,
}

impl Holder {
    /// A holder copying with `copier` and recording through `record`,
    /// counting its requests in `activity`, which the node's drain reads;
    /// it confirms with the ephemeral id `record` was claimed for.
    #[must_use]
    pub fn new(
        copier: Arc<dyn CopyFiles>,
        record: Arc<GroupRecord>,
        state: Arc<dyn HolderState>,
        activity: Arc<Activity>,
    ) -> Self {
        Self {
            copier,
            record,
            state,
            activity,
        }
    }

    /// Answers one request: refuses while draining or not self-valid,
    /// copies every file, records the shard, then confirms only if this
    /// process still owns its record and its lease is still self-valid and
    /// it is still not draining.
    #[must_use]
    pub fn confirm(&self, ask: &CopyConfirmRequest) -> CopyConfirmResponse {
        self.confirm_after(ask, Duration::ZERO)
    }

    /// [`Self::confirm`] for a request that waited `waited` for a worker:
    /// one that waited as long as its deadline or longer is answered
    /// [`Refusal::Expired`] before any copy, since its asker has stopped
    /// waiting (docs/specs/ebs-recopy-time). A release is applied however
    /// long it waited.
    #[must_use]
    pub fn confirm_after(&self, ask: &CopyConfirmRequest, waited: Duration) -> CopyConfirmResponse {
        let answers = self.activity.answers();
        if ask.release {
            let response = self.release(ask);
            answers.released(&response);
            return response;
        }
        let response = self.answer(ask, waited);
        answers.answered(ask.bulk, &response);
        response
    }

    fn answer(&self, ask: &CopyConfirmRequest, waited: Duration) -> CopyConfirmResponse {
        if ask
            .deadline_millis
            .is_some_and(|millis| waited >= Duration::from_millis(millis))
        {
            self.activity.expired();
            return CopyConfirmResponse::Refused(Refusal::Expired);
        }
        // In flight before the draining flag is read, until the answer.
        let _flight = self.activity.enter();
        // When the asker stops waiting: what it allowed, less the wait.
        let until = ask.deadline_millis.and_then(|millis| {
            let left = Duration::from_millis(millis).saturating_sub(waited);
            Instant::now().checked_add(left)
        });
        match self.try_confirm(ask, until) {
            Ok(()) => CopyConfirmResponse::Confirmed {
                // ALLOC: the ephemeral id, one an answer.
                ephemeral_id: {
                    self.activity.confirmed();
                    self.record.holdings().ephemeral().to_owned()
                },
            },
            Err(reason) => CopyConfirmResponse::Refused(reason),
        }
    }

    /// The writer's release of its own sets below `ask`'s generation, as
    /// a writer's release is applied, not counted among the
    /// answers to other writers; whether it was applied.
    #[must_use]
    pub fn release_own(&self, ask: &CopyConfirmRequest) -> bool {
        matches!(self.release(ask), CopyConfirmResponse::Confirmed { .. })
    }

    /// Lets go of this node's own set for the commit `ask` names (its term
    /// and generation): the writer took the shard again at a newer term
    /// over the same generation, so that commit can never publish. Applied
    /// whatever the disk, the draining flag or the lease: it only frees.
    /// Whether it was let go (or was not kept).
    pub fn drop_own(&self, ask: &CopyConfirmRequest) -> bool {
        // ALLOC: one shard name, the uuid (at most 64 bytes) and a number.
        let shard = format!("{}/{}", ask.index_uuid, ask.shard);
        if check_holding_name(&shard).is_err() || !plain_uuid(&ask.index_uuid) {
            return false;
        }
        let key = CommitKey {
            term: ask.term,
            generation: ask.generation,
        };
        self.copier.drop_set(&shard, key).is_ok()
    }

    /// A writer's release, applied whatever the disk, the draining flag,
    /// the record's owner or the lease: it only frees. Answered with this
    /// process's id, which the writer does not read.
    fn release(&self, ask: &CopyConfirmRequest) -> CopyConfirmResponse {
        // ALLOC: one shard name, the uuid (at most 64 bytes) and a number.
        let shard = format!("{}/{}", ask.index_uuid, ask.shard);
        if check_holding_name(&shard).is_err() || !plain_uuid(&ask.index_uuid) {
            return CopyConfirmResponse::Refused(Refusal::CopyFailed);
        }
        match self.copier.release(&shard, ask.generation) {
            Ok(()) => CopyConfirmResponse::Confirmed {
                // ALLOC: the ephemeral id, one an answer.
                ephemeral_id: self.record.holdings().ephemeral().to_owned(),
            },
            Err(_) => CopyConfirmResponse::Refused(Refusal::CopyFailed),
        }
    }

    /// Refuses while draining (unless `own`: a draining writer still keeps
    /// its own copy) or not self-valid.
    fn standing(&self, own: bool) -> Result<(), Refusal> {
        if !own && self.state.draining() {
            return Err(Refusal::Draining);
        }
        if !self.state.self_valid() {
            return Err(Refusal::NotValid);
        }
        Ok(())
    }

    /// Keeps the writer's own copy of the commit `ask` names, read from
    /// `source` (its own directory): copied, fsynced and pinned, then the
    /// shard recorded, as a holder's answer; draining or not.
    ///
    /// # Errors
    ///
    /// Why it was not kept, as a holder would refuse.
    pub fn keep_own(
        &self,
        ask: &CopyConfirmRequest,
        source: &dyn RangeSource,
    ) -> Result<(), Refusal> {
        self.keep(ask, Some(source), None, true)
    }

    /// [`Self::keep_own`], and whether the copy may count towards the
    /// commit's copies: not once this node drains (it is kept as the
    /// source holders copy from, and a drain may let it go). A copy that
    /// may count is in flight on the holder's [`Activity`] from before the
    /// draining flag is read, and stamps it as a confirmation once kept, so
    /// a drain's barrier waits it out as any holder's answer.
    ///
    /// # Errors
    ///
    /// Why it was not kept, as a holder would refuse.
    pub fn keep_own_counted(
        &self,
        ask: &CopyConfirmRequest,
        source: &dyn RangeSource,
    ) -> Result<bool, Refusal> {
        let _flight = self.activity.enter();
        let counted = !self.state.draining();
        self.keep_own(ask, source)?;
        if counted {
            self.activity.confirmed();
        }
        Ok(counted)
    }

    /// Whether this node drains now: its own copies count for nothing.
    #[must_use]
    pub fn draining(&self) -> bool {
        self.state.draining()
    }

    /// Keeps the commit a successor writer opens an `ebs` shard from,
    /// copied from the nodes `ask` names (never the object store), waiting
    /// no longer than `until`: pinned, fsynced, then the shard recorded, as
    /// a holder's answer, draining or not. An ask naming no source is
    /// refused [`Refusal::NoPeerCopy`] with nothing copied.
    ///
    /// # Errors
    ///
    /// Why it was not kept, as a holder would refuse.
    pub fn keep_taken(
        &self,
        ask: &CopyConfirmRequest,
        until: Option<Instant>,
    ) -> Result<(), Refusal> {
        if ask.sources.is_empty() {
            return Err(Refusal::NoPeerCopy);
        }
        self.keep(ask, None, until, true)
    }

    fn try_confirm(&self, ask: &CopyConfirmRequest, until: Option<Instant>) -> Result<(), Refusal> {
        self.keep(ask, None, until, false)
    }

    /// Copies `ask`'s files, from `own` when the writer keeps its own copy,
    /// then records the shard; a copy from named sources waits no longer
    /// than `until`. A keep for this node's own writer (`writer`) is made
    /// while draining too.
    fn keep(
        &self,
        ask: &CopyConfirmRequest,
        own: Option<&dyn RangeSource>,
        until: Option<Instant>,
        writer: bool,
    ) -> Result<(), Refusal> {
        // ALLOC: one shard name, the uuid (at most 64 bytes) and a number.
        let shard = format!("{}/{}", ask.index_uuid, ask.shard);
        // A name the record cannot hold is refused before any copy: no
        // node could confirm it, so the writer must not ask again.
        if check_holding_name(&shard).is_err() || !plain_uuid(&ask.index_uuid) {
            return Err(Refusal::CopyFailed);
        }
        // A copy of a shard on node disks (its writer's own, or from named
        // nodes) is kept only under its index's name: the GC and the repair
        // look a record line up by it, and never an unnamed one.
        if (own.is_some() || !ask.sources.is_empty()) && ask.index_name.is_none() {
            return Err(Refusal::CopyFailed);
        }
        self.standing(writer)?;
        // Until the answer, the record write included.
        self.copier.begin(&shard);
        let _answering = Answering(&*self.copier, &shard);
        let key = CommitKey {
            term: ask.term,
            generation: ask.generation,
        };
        let base = ask
            .base
            .map(|(term, generation)| CommitKey { term, generation });
        let shape = match (ask.claim, base) {
            (true, base) => Files::Claim(base),
            (false, None) => Files::Whole,
            (false, Some(base)) => Files::Over(base),
        };
        let named = (shard.as_str(), ask.index_name.as_deref());
        let copied = match own {
            Some(source) => self.copier.copy_from(named, key, shape, &ask.files, source),
            None if !ask.sources.is_empty() => self.copier.copy_peers(
                named,
                (key, shape),
                &ask.files,
                (&ask.sources, ask.bulk, until),
            ),
            None if ask.bulk => self.copier.copy_bulk(named, key, shape, &ask.files),
            None => self.copier.copy(named, key, shape, &ask.files),
        };
        copied.map_err(|e| match e {
            CopyFailure::NoRoom => Refusal::NoRoom,
            CopyFailure::Busy => Refusal::Busy,
            CopyFailure::Failed => Refusal::CopyFailed,
            CopyFailure::Stale => Refusal::Stale,
            CopyFailure::NeedWhole => Refusal::NeedWhole,
            CopyFailure::NoSource => Refusal::NoPeerCopy,
            CopyFailure::Expired => Refusal::Expired,
        })?;
        // Named once the writer says which index: a repair walk reads the
        // index by its name (docs/specs/ebs-repair-walk).
        match self
            .record
            .add(&oss_format::holding_line(&shard, ask.index_name.as_deref()))
        {
            Ok(true) => {}
            Ok(false) | Err(HoldingsError::Fenced) => return Err(Refusal::NotOwned),
            // A chunk at its bound or unreadable does not clear by asking
            // again: ask another node.
            Err(HoldingsError::Full | HoldingsError::Corrupt(_)) => return Err(Refusal::NoRoom),
            Err(HoldingsError::Refused(_)) => return Err(Refusal::CopyFailed),
            Err(HoldingsError::Store(_)) => return Err(Refusal::Busy),
        }
        self.standing(writer)
    }
}

/// Whether `uuid` names one index unambiguously: not empty, and no `/`,
/// which separates it from the shard number in a holdings name.
fn plain_uuid(uuid: &str) -> bool {
    !uuid.is_empty() && !uuid.contains('/')
}

/// Answers `internal:serverless/copy/confirm` with a [`Holder`], or with
/// [`Refusal::Off`] when EBS mode is off on this node.
pub struct ConfirmHandler {
    holder: Option<Arc<Holder>>,
}

impl ConfirmHandler {
    /// Answers with `holder`; `None` refuses every request as off.
    #[must_use]
    pub fn new(holder: Option<Arc<Holder>>) -> Self {
        Self { holder }
    }
}

impl Handler for ConfirmHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = CopyConfirmRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status(MALFORMED_CONFIRM, "BAD_REQUEST"))?;
        let answer = match &self.holder {
            Some(holder) => holder.confirm_after(&ask, oss_transport::server::waited()),
            None => CopyConfirmResponse::Refused(Refusal::Off),
        };
        answer
            .write(out)
            .map_err(|_| RemoteException::status("copy confirm answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests;
