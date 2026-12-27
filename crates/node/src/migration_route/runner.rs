//! A started migration's thread: runs it on this node's writer, moves its
//! record through its phases, and moves the source's aliases at cutover.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_types::settings::{LongSetting, Source};
use oss_writer::bulk::{IdGenerator, IndexInfo};

use crate::alias_route::AliasService;
use crate::writer::WriterRole;
use crate::writer::migrate::record::{self, Phase, Record};
use crate::writer::migrate::run::{Ran, RunHooks, RunPlan};
use crate::writer::migrate::settings as s;
use crate::writer::migrate::sink::RoleSink;
use crate::writer::migrate::subset::{Kind, Subset};

/// How many times a fence held too long is tried again.
const FENCE_TRIES: u32 = 3;

/// What a running migration is told from outside.
#[derive(Default)]
pub(super) struct Control {
    /// `_cancel` arrived.
    pub cancel: AtomicBool,
    /// The signals that arrived, by name.
    pub signals: Mutex<Vec<String>>,
}

impl Control {
    fn signalled(&self, name: &str) -> bool {
        self.signals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|s| s == name)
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
    pub subset: Option<Subset>,
    pub kinds: HashMap<String, Kind>,
    pub record: Record,
    pub generation: u64,
    pub control: Arc<Control>,
}

/// The run's settings, as the cluster register held them at start.
pub(super) struct Tuning {
    bulk: (usize, usize),
    pin: (Duration, u64),
    converge: (u64, u64),
    hold: Duration,
    guard: Duration,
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
        }
    }
}

/// The record as the run last wrote it.
struct Kept<'a> {
    job: &'a Job,
    at: RefCell<(Record, u64)>,
}

impl Kept<'_> {
    /// Moves the record by `change`: one conditional PUT.
    fn advance(&self, change: impl FnOnce(&mut Record)) -> Result<(), String> {
        let mut at = self.at.borrow_mut();
        let mut next = at.0.clone();
        change(&mut next);
        let generation = record::swap(&*self.job.store, &self.job.base, at.1, &next)?
            .ok_or("the migration record was changed by another writer")?;
        *at = (next, generation);
        Ok(())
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
        self.job.control.cancel.load(Ordering::Acquire)
    }

    fn may_fence(&self) -> bool {
        let at = self.at.borrow();
        at.0.wait_for_signal
            .as_deref()
            .is_none_or(|name| self.job.control.signalled(name))
    }

    fn cutover(&self) -> Result<(), String> {
        let source = &self.job.source.name;
        let meta = self
            .job
            .aliases
            .index_meta(source)?
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("source [{source}] was deleted"))?;
        let target = self.at.borrow().0.target.clone();
        self.job
            .aliases
            .cut_over(source, &target, &meta.aliased_by)
            .map(|_| ())
    }
}

/// Runs `job` to its end, leaving its record in a final phase.
pub(super) fn run(job: &Job, tuning: &Tuning) {
    let kept = Kept {
        job,
        at: RefCell::new((job.record.clone(), job.generation)),
    };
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
    };
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&job.role, &mut ids);
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        job.role.migrate_run(&plan, &mut sink, &kept)
    }))
    .unwrap_or_else(|_| Err("the migration's thread panicked".to_owned()));
    let end = match ran {
        Ok(Ran::CutOver { copied, tail }) => kept.advance(|r| {
            r.phase = Phase::CutOver;
            r.copied = copied;
            r.tail = tail;
        }),
        Ok(Ran::Cancelled) => kept.advance(|r| r.phase = Phase::Cancelled),
        Err(reason) => {
            oss_obs::warn!(
                "migration failed",
                id = job.record.id.as_str(),
                reason = reason.as_str()
            );
            kept.advance(|r| {
                r.phase = Phase::Failed;
                r.reason = Some(reason);
            })
        }
    };
    if let Err(e) = end {
        oss_obs::warn!(
            "migration record not moved to its end",
            id = job.record.id.as_str(),
            reason = e.as_str()
        );
    }
}
