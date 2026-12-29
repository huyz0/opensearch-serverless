//! A started migration's thread: runs it on this node's writer, moves its
//! record through its phases, and moves the source's aliases at cutover.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_reader::subset_count::MatchCount;
use oss_types::settings::{LongSetting, Source};
use oss_writer::bulk::{IdGenerator, IndexInfo};

use crate::alias_route::AliasService;
use crate::writer::WriterRole;
use crate::writer::migrate::count::{Check, MatchCounter};
use crate::writer::migrate::record::{self, Phase, Record};
use crate::writer::migrate::run::{Ran, RunHooks, RunPlan};
use crate::writer::migrate::settings as s;
use crate::writer::migrate::sink::RoleSink;
use crate::writer::migrate::subset::{Kind, Subset};

/// How many times a fence held too long is tried again.
const FENCE_TRIES: u32 = 3;

/// Times the aliases are swapped before an alias left over is reported.
const CUTOVER_TRIES: u32 = 3;

/// Times the run's last record write is tried.
const END_TRIES: u32 = 3;

/// Times a record write is made again on a record another node changed.
const ADVANCE_TRIES: u32 = 4;

/// A migration started here, and what it is told from outside.
pub(super) struct Control {
    /// The source index's uuid.
    pub source_uuid: String,
    /// The target index's uuid.
    pub target_uuid: String,
    /// The signal the run waits for, if any.
    pub signal: Option<String>,
    /// Its tenant, whose runs a free slot is shared out by.
    pub tenant: String,
    /// `_cancel` arrived.
    pub cancel: AtomicBool,
    /// The run's signal arrived.
    pub signalled: AtomicBool,
}

impl Control {
    /// A control for a run of `tenant` from `source_uuid` into
    /// `target_uuid`.
    pub(super) fn new(
        (source_uuid, target_uuid): (&str, &str),
        signal: Option<&str>,
        tenant: &str,
    ) -> Self {
        Self {
            source_uuid: source_uuid.to_owned(),
            target_uuid: target_uuid.to_owned(),
            signal: signal.map(str::to_owned),
            tenant: tenant.to_owned(),
            cancel: AtomicBool::new(false),
            signalled: AtomicBool::new(false),
        }
    }

    /// Whether this run reads or writes an index `other` reads or writes.
    pub(super) fn overlaps(&self, other: &Control) -> bool {
        [&self.source_uuid, &self.target_uuid]
            .iter()
            .any(|u| **u == other.source_uuid || **u == other.target_uuid)
    }
}

/// How long a run waiting to copy a shard sleeps before it looks at its
/// cancel again.
const COPY_WAIT: Duration = Duration::from_millis(100);

/// The source shards copied on this node now, bounded by
/// `serverless.migration.max_shards_per_node`.
#[derive(Default)]
pub(super) struct Copies {
    now: Mutex<u64>,
    freed: Condvar,
}

/// The migrations started here, by id.
pub(super) type Running = Arc<Mutex<HashMap<String, Arc<Control>>>>;

/// Takes migration `id` out of `running` when dropped, a panic included.
pub(super) struct Leave {
    pub running: Running,
    pub id: String,
    /// Woken once the slot is free, so a queued start takes it.
    pub soon: Arc<super::adopt::Soon>,
}

impl Drop for Leave {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
        self.soon.wake();
    }
}

/// Everything a run needs, owned by its thread.
pub(super) struct Job {
    pub role: Arc<WriterRole>,
    pub aliases: Arc<AliasService>,
    pub store: Arc<dyn BlobStore>,
    pub base: String,
    pub node: String,
    pub source: IndexInfo,
    pub target: IndexInfo,
    pub matching: Option<MatchCount>,
    pub subset: Option<Subset>,
    pub kinds: HashMap<String, Kind>,
    pub record: Record,
    /// This process's ephemeral id, which its lease names.
    pub ephemeral: String,
    pub generation: u64,
    /// The run's generation in the target's seal.
    pub seal: u64,
    /// A resume of a run that stopped: the target is swept once every
    /// shard is copied again.
    pub resumed: bool,
    /// The cluster's registry bucket count.
    pub buckets: u32,
    pub control: Arc<Control>,
    pub copies: Arc<Copies>,
    /// Failed runs to resume on their own once due.
    pub soon: Arc<super::adopt::Soon>,
}

/// The run's settings, as the cluster register held them at start.
pub(super) struct Tuning {
    bulk: (usize, usize),
    pin: (Duration, u64),
    converge: (u64, u64),
    hold: Duration,
    guard: Duration,
    copies: u64,
    /// The most attempts, and the first wait before one.
    pub(super) attempts: (u32, u64),
}

impl Tuning {
    /// The settings in `values`, each at its default when unset or unreadable.
    pub(super) fn of(values: &dyn Source) -> Self {
        let long = |setting: &LongSetting| setting.get(values).unwrap_or(setting.default());
        let unsigned = |setting: &LongSetting| u64::try_from(long(setting)).unwrap_or(1);
        let millis = |setting: &LongSetting| Duration::from_millis(unsigned(setting));
        let size = |setting: &LongSetting| usize::try_from(unsigned(setting)).unwrap_or(usize::MAX);
        Self {
            bulk: (size(&s::BULK_DOCS), size(&s::BULK_BYTES)),
            pin: (millis(&s::PIN_MILLIS), unsigned(&s::MAX_PINNED_BLOBS)),
            converge: (unsigned(&s::CONVERGE_OPS), unsigned(&s::MAX_ROUNDS)),
            hold: millis(&s::HOLD_MILLIS),
            guard: millis(&s::GUARD_MILLIS),
            copies: unsigned(&s::MAX_SHARDS_PER_NODE),
            attempts: (
                u32::try_from(long(&s::MAX_ATTEMPTS)).unwrap_or(0),
                unsigned(&s::RETRY_MILLIS),
            ),
        }
    }
}

/// The record as the run last wrote or read it.
struct Kept<'a> {
    job: &'a Job,
    at: RefCell<(Record, u64)>,
    /// Where a nudge from another node reaches the run.
    seat: crate::writer::migrate::nudge::Seat<'a>,
    /// The record names another run now (a resume or an adoption took it):
    /// this run stops and writes nothing more to it.
    taken: std::cell::Cell<bool>,
    /// The record was read before the run's first fence.
    fence_read: std::cell::Cell<bool>,
    /// An alias the cutover could not move, said in the final record.
    note: RefCell<Option<String>>,
    /// The most source shards copied on this node at once.
    copies: u64,
}

impl Kept<'_> {
    /// Moves the record by `change`: one conditional PUT. A record another
    /// node changed (a cancel or a signal written there) is read again,
    /// what it asks taken, and `change` made on it; one that names another
    /// run is left as it is, and this run stops.
    fn advance(&self, change: impl Fn(&mut Record)) -> Result<(), String> {
        for _ in 0..ADVANCE_TRIES {
            if self.taken.get() {
                break;
            }
            let (mut next, generation) = {
                let at = self.at.borrow();
                (at.0.clone(), at.1)
            };
            change(&mut next);
            if let Some(moved) = record::swap(&*self.job.store, &self.job.base, generation, &next)?
            {
                *self.at.borrow_mut() = (next, moved);
                return Ok(());
            }
            self.refresh()?;
        }
        if self.taken.get() {
            return Err("the migration record names another run now".to_owned());
        }
        Err("the migration record kept changing under its run".to_owned())
    }

    /// Reads the record again and takes what it asks: a cancel, the run's
    /// signal, or that another run took it.
    fn refresh(&self) -> Result<(), String> {
        let (record, generation) =
            record::read(&*self.job.store, &self.job.base, &self.job.record.id)?
                .ok_or("the migration record is gone")?;
        // A final record was ended by another writer: this run's work is
        // over too.
        let ours = !record.phase.is_final()
            && record.node.as_deref() == Some(self.job.node.as_str())
            && record.ephemeral.as_deref() == Some(self.job.ephemeral.as_str())
            // A later generation in the seal is a later run's.
            && record.seal.is_none_or(|seal| seal <= self.job.seal);
        let control = &self.job.control;
        if !ours {
            self.taken.set(true);
            control.cancel.store(true, Ordering::Release);
            return Ok(());
        }
        if record.cancel_requested {
            control.cancel.store(true, Ordering::Release);
        }
        if control
            .signal
            .as_ref()
            .is_some_and(|signal| record.signals.iter().any(|s| s == signal))
        {
            control.signalled.store(true, Ordering::Release);
        }
        *self.at.borrow_mut() = (record, generation);
        Ok(())
    }

    /// Reads the record when another node said it changed.
    fn heed(&self) {
        if !self.seat.take() {
            return;
        }
        if let Err(e) = self.refresh() {
            oss_obs::warn!(
                "migration record not read after a nudge",
                id = self.job.record.id.as_str(),
                reason = e.as_str()
            );
        }
    }
}

impl RunHooks for Kept<'_> {
    fn caught_up(&self, copied: u64, tail: u64) -> Result<(), String> {
        self.advance(|r| {
            r.phase = Phase::CatchingUp;
            r.copied = copied;
            r.tail = tail;
        })
    }

    fn cancelled(&self) -> bool {
        self.heed();
        self.job.control.cancel.load(Ordering::Acquire)
    }

    fn may_copy(&self) -> bool {
        let copies = &self.job.copies;
        let mut now = copies.now.lock().unwrap_or_else(PoisonError::into_inner);
        while *now >= self.copies {
            if self.cancelled() {
                return false;
            }
            now = copies
                .freed
                .wait_timeout(now, COPY_WAIT)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *now = now.saturating_add(1);
        true
    }

    fn copied(&self) {
        {
            let copies = &self.job.copies;
            let mut now = copies.now.lock().unwrap_or_else(PoisonError::into_inner);
            *now = now.saturating_sub(1);
            copies.freed.notify_one();
        }
        // A shard copied: the record is read once, so a cancel or a signal
        // whose nudge did not arrive is seen without a timer. Not while a
        // panic unwinds the copy.
        if std::thread::panicking() {
            return;
        }
        if let Err(e) = self.refresh() {
            oss_obs::warn!(
                "migration record not read after a copy",
                id = self.job.record.id.as_str(),
                reason = e.as_str()
            );
        }
    }

    fn may_fence(&self) -> bool {
        self.heed();
        let may =
            self.job.control.signal.is_none() || self.job.control.signalled.load(Ordering::Acquire);
        // Once before its first fence the record is read, so a cancel whose
        // nudge was lost is still taken before anything is cut over.
        if may
            && !self.fence_read.replace(true)
            && let Err(e) = self.refresh()
        {
            oss_obs::warn!(
                "migration record not read before its fence",
                id = self.job.record.id.as_str(),
                reason = e.as_str()
            );
        }
        may
    }

    fn cutover(&self) -> Result<(), String> {
        let source = &self.job.source.name;
        let meta = self
            .job
            .aliases
            .index_meta(source)?
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("source [{source}] was deleted"))?;
        let target = &self.job.record.target;
        let mut moved = 0usize;
        let mut failed = None;
        // An alias moved is the commit point: once one names the target the
        // source must be guarded, so the rest are tried again, and an alias
        // left over is said in the record rather than failing the run.
        for _ in 0..CUTOVER_TRIES {
            let done = self
                .job
                .aliases
                .cut_over(source, target, &meta.aliased_by)?;
            moved = moved.saturating_add(done.moved.len());
            failed = done.failed;
            if failed.is_none() {
                return Ok(());
            }
        }
        let Some((alias, why)) = failed else {
            return Ok(());
        };
        if moved == 0 {
            // ALLOC: error path; one message.
            return Err(format!("alias [{alias}] could not be moved: {why}"));
        }
        oss_obs::warn!(
            "migration cut over with an alias left on its source",
            id = self.job.record.id.as_str(),
            alias = alias.as_str(),
            reason = why.as_str()
        );
        // ALLOC: one message.
        *self.note.borrow_mut() = Some(format!(
            "cut over, but alias [{alias}] still names the source: {why}"
        ));
        Ok(())
    }
}

/// Runs `job` to its end, leaving its record in a final phase.
pub(super) fn run(job: &Job, tuning: &Tuning) {
    let kept = Kept {
        job,
        at: RefCell::new((job.record.clone(), job.generation)),
        seat: job.role.migration_nudges().enter(&job.record.id),
        taken: std::cell::Cell::new(false),
        fence_read: std::cell::Cell::new(false),
        note: RefCell::new(None),
        copies: tuning.copies,
    };
    let counter = job
        .matching
        .as_ref()
        .map(|m| move |reader: &oss_writer::index::DirectoryReader| m.count(reader));
    let plan = RunPlan {
        source: &job.source,
        target: &job.record.target,
        subset: job.subset.as_ref(),
        kinds: &job.kinds,
        node: &job.node,
        bulk: tuning.bulk,
        pin: tuning.pin,
        converge: tuning.converge,
        hold: tuning.hold,
        guard: tuning.guard,
        fence_tries: FENCE_TRIES,
        check: Some(Check {
            target: &job.target,
            generation: Some(job.seal),
            matching: counter.as_ref().map(|c| c as &MatchCounter<'_>),
        }),
        sweep: job.resumed.then_some(&job.target),
    };
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&job.role, &mut ids).with_generation(job.seal);
    // Where the run runs and which run of the target's seal it is, before
    // anything is copied: a resume reads both.
    let begun = kept.advance(|r| {
        r.node = Some(job.node.clone());
        r.ephemeral = Some(job.ephemeral.clone());
        r.seal = Some(job.seal);
    });
    let ran = begun.and_then(|()| job.role.migrate_run(&plan, &mut sink, &kept));
    if let Err(reason) = &ran {
        oss_obs::warn!(
            "migration failed",
            id = job.record.id.as_str(),
            reason = reason.as_str()
        );
    }
    let note = kept.note.borrow_mut().take();
    let end = |r: &mut Record| match &ran {
        Ok(Ran::CutOver { copied, tail }) => {
            r.phase = Phase::CutOver;
            // A cancel that came after the fence is not honoured.
            r.cancel_requested = false;
            r.copied = *copied;
            r.tail = *tail;
            r.reason.clone_from(&note);
        }
        Ok(Ran::Cancelled) => r.phase = Phase::Cancelled,
        // A cancel asked of a run that then failed is honoured: it is
        // never resumed on its own.
        Err(reason) if r.cancel_requested => {
            r.phase = Phase::Cancelled;
            r.reason = Some(reason.clone());
        }
        Err(reason) => {
            r.phase = Phase::Failed;
            r.reason = Some(reason.clone());
            // A run that never named its seal copied nothing: a resume of it
            // is refused, so it is not queued for one.
            r.retry_at_millis = r
                .seal
                .and_then(|_| super::adopt::retry_at(reason, r.attempts, tuning.attempts));
        }
    };
    let mut last = Ok(());
    for attempt in 0..END_TRIES {
        if kept.taken.get() {
            last = Err("the migration record names another run now".to_owned());
            break;
        }
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(
                200u64.saturating_mul(u64::from(attempt)),
            ));
        }
        last = kept.advance(end);
        if last.is_ok() {
            break;
        }
    }
    if last.is_ok() {
        let (ended, _) = &*kept.at.borrow();
        match ended.retry_at_millis {
            // Resumed on its own once due, by this node or, if it is gone,
            // by the owner of its bucket.
            Some(at) => job.soon.add(at, &job.record.id),
            None => super::ended::mark_final(&*job.store, (&job.base, job.buckets), &job.record),
        }
    }
    if let Err(e) = last {
        oss_obs::warn!(
            "migration record not moved to its end",
            id = job.record.id.as_str(),
            reason = e.as_str()
        );
    }
}
