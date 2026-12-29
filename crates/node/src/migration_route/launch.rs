//! Running a checked migration on this node: the reservation, the record,
//! the target's seal and the run's thread, for a start and for a resume.
//!
//! A resume (`POST /_serverless/migrations/{id}/_resume`) runs a run that
//! failed or was cancelled again, under the same id, into the same target,
//! on the node that now writes every source shard: each shard is copied
//! again from its commit, and the target is swept of what the source no
//! longer holds before the tail (docs/specs/index-migration AC-7).

use std::sync::Arc;

use oss_doc::mapping::json::Json;
use oss_rest::{JSON, Request, Response, RestError};

use super::runner::{self, Control, Job, Leave, Tuning};
use super::start::{self, Start};
use super::{MigrationService, exists, refuse, unavailable};

pub(super) use super::enqueue::queue_bounds;
use crate::writer::migrate::bucket;
use crate::writer::migrate::record::{self, Phase, Record};
use crate::writer::migrate::seal;

/// The start body a record was started with.
pub(super) fn body_of(record: &Record) -> Vec<u8> {
    // ALLOC: one body, bounded by the record's bound.
    let mut members = vec![
        ("source".to_owned(), Json::Str(record.source.clone())),
        ("target".to_owned(), Json::Str(record.target.clone())),
    ];
    if let Some(query) = &record.query {
        members.push(("query".to_owned(), query.clone()));
    }
    if let Some(signal) = &record.wait_for_signal {
        members.push(("wait_for_signal".to_owned(), Json::Str(signal.clone())));
    }
    Json::Obj(members).to_json().into_bytes()
}

/// How a run is resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resume {
    /// Asked for on its route: the attempts start again.
    Asked,
    /// Taken over from a node that is gone: the attempts go on.
    TakeOver,
    /// Resumed on its own after a failure that may pass: one attempt more,
    /// and only while its record still waits.
    Retry,
}

impl MigrationService {
    /// Resumes migration `id`, which failed or was cancelled, here.
    pub(super) fn resume(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::id(req)?;
        self.resume_id(&id, Resume::Asked)?;
        resp.send(200, JSON, br#"{"accepted":true}"#)
    }

    /// Resumes migration `id` here, as its route does, or as `how` says.
    pub(super) fn resume_id(&self, id: &str, how: Resume) -> Result<(), RestError> {
        let id = id.to_owned();
        let (record, at) = record::read(&*self.store, &self.base, &id)
            .map_err(unavailable)?
            .ok_or_else(|| {
                refuse(
                    404,
                    "resource_not_found_exception",
                    format!("migration [{id}] missing"),
                )
            })?;
        if let Some(why) = self.not_resumable(&id, &record) {
            return Err(refuse(409, "illegal_state_exception", why));
        }
        // Judged on this read, which the record's swap is made against: a
        // cancel or a resume since then is never undone by a retry.
        if how == Resume::Retry
            && !(record.phase == Phase::Failed && record.retry_at_millis.is_some())
        {
            return Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!("migration [{id}] no longer waits to be resumed"),
            ));
        }
        if record.seal.is_none() {
            // Its run stopped before it named its seal generation, so
            // before it copied anything: the target holds none of it.
            return Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!(
                    "migration [{id}] stopped before it copied anything: start a new migration instead"
                ),
            ));
        }
        let checked = start::check(&self.role, &self.aliases, &body_of(&record))
            .map_err(RestError::illegal_argument)?;
        if checked.source.uuid != record.source_uuid {
            return Err(RestError::illegal_argument(format!(
                "source [{}] was deleted and created again since migration [{id}] started",
                record.source
            )));
        }
        self.launch(&id, checked, Prior::Resumed(record, at), how)
            .map(|_| ())
    }

    /// Why migration `id`, as `record` holds it, cannot be resumed here: a
    /// run cut over, or one still running. A run in `copying` or
    /// `catching_up` resumes once no live lease names its process (it
    /// stopped without writing its end); a late write of that process is
    /// refused by the seal the resume moves on, and its record writes by
    /// the record's compare-and-swap.
    fn not_resumable(&self, id: &str, record: &Record) -> Option<String> {
        if record.queued && record.phase == Phase::Copying {
            // ALLOC: error path; one message.
            return Some(format!(
                "migration [{id}] is queued: it starts when a slot frees, or cancel it"
            ));
        }
        match record.phase {
            Phase::Failed | Phase::Cancelled => return None,
            // ALLOC: error path; one message.
            Phase::CutOver => return Some(format!("migration [{id}] already cut over")),
            Phase::Copying | Phase::CatchingUp => {}
        }
        if self.running().contains_key(id) {
            // ALLOC: error path; one message.
            return Some(format!("migration [{id}] runs on this node"));
        }
        let (Some(node), Some(ephemeral)) = (&record.node, &record.ephemeral) else {
            // ALLOC: error path; one message.
            return Some(format!(
                "migration [{id}] has not said where it runs yet: try again"
            ));
        };
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        if live.is_empty() {
            // ALLOC: error path; one message.
            return Some(format!(
                "migration [{id}] ran on [{node}]: this node does not know the live members yet"
            ));
        }
        let running = live
            .iter()
            .any(|l| &l.node_id == node && &l.ephemeral_id == ephemeral)
            && !(node == &self.node && ephemeral == &self.ephemeral);
        // ALLOC: error path; one message.
        running.then(|| format!("migration [{id}] still runs on [{node}]: cancel it there"))
    }

    /// Reserves, records, seals and runs `checked` as migration `id`: a
    /// new one, a queued one taking the slot reserved for it, or a resume
    /// of a record. A new one past the running limit is queued instead,
    /// while the queue has room.
    pub(super) fn launch(
        &self,
        id: &str,
        checked: Start,
        prior: Prior,
        how: Resume,
    ) -> Result<Launched, RestError> {
        let values = match &prior {
            // The queue's drain read the settings for this start.
            Prior::Dequeued(..) => self.cluster.live().current(),
            _ => {
                self.cluster.read().map_err(unavailable)?;
                self.cluster.live().current()
            }
        };
        let control = match &prior {
            Prior::Dequeued(_, _, control) => Arc::clone(control),
            _ => {
                let tenant = self
                    .role
                    .group_of(&checked.source.name)
                    .unwrap_or_else(|| checked.source.name.clone());
                let control = Arc::new(Control::new(
                    (&checked.source.uuid, &checked.target_info.uuid),
                    checked.wait_for_signal.as_deref(),
                    &tenant,
                ));
                if self.reserve(id, &control, &prior, &*values)? {
                    return self.enqueue(id, checked, control);
                }
                control
            }
        };
        let leave = Leave {
            running: Arc::clone(&self.running),
            id: id.to_owned(),
            soon: Arc::clone(&self.soon),
        };
        let resumed = matches!(prior, Prior::Resumed(..));
        // Counted once the start is reserved, so a start refused for the
        // running limit or an overlap opens no target shard. A resume's
        // target holds what its earlier run copied.
        if !resumed {
            self.empty_target(&checked)?;
        }
        let was = match &prior {
            Prior::New => None,
            Prior::Dequeued(was, ..) | Prior::Resumed(was, _) => Some(was),
        };
        let mut record = self.record_of(id, &checked, was);
        // A queued start keeps its start and its asks.
        if let Prior::Dequeued(was, ..) = &prior {
            record.started_millis = was.started_millis;
            record.signals.clone_from(&was.signals);
        }
        record.attempts = match (&prior, how) {
            (Prior::Resumed(was, _), Resume::Retry) => was.attempts.saturating_add(1),
            (Prior::Resumed(was, _), Resume::TakeOver) => was.attempts,
            _ => 0,
        };
        let buckets = self.bucket_count()?;
        // The run is registered in its bucket before its record exists, so
        // a node walking the buckets never misses a run that has one. A
        // queued start's entry is this run's already.
        if !matches!(prior, Prior::Dequeued(..)) {
            let entry = super::ended::entry_of(&record);
            // A resume's entry is made this run's.
            bucket::put(
                &*self.store,
                &crate::writer::migrate::bucket::migrations(&self.base),
                buckets,
                &entry,
            )
            .map_err(unavailable)?;
        }
        // The record is this run's first, by a conditional write, so two
        // starts, or two resumes, never both move the seal.
        let written = match &prior {
            Prior::New => record::create(&*self.store, &self.base, &record),
            Prior::Dequeued(_, at, _) | Prior::Resumed(_, at) => {
                record::swap(&*self.store, &self.base, *at, &record)
            }
        };
        let Some(generation) = written.map_err(unavailable)? else {
            return Err(match prior {
                Prior::New => {
                    // The entry put above names this start; the record
                    // names the run that won it.
                    super::ended::restore_entry(&*self.store, (&self.base, buckets), id);
                    exists(id)
                }
                // A signal, or an older build's rewrite, moved it: the
                // queue tries it again from a fresh read.
                Prior::Dequeued(..) => {
                    unavailable(format!("migration [{id}] was changed while it was queued"))
                }
                Prior::Resumed(..) => {
                    super::ended::restore_entry(&*self.store, (&self.base, buckets), id);
                    refuse(
                        409,
                        "illegal_state_exception",
                        // ALLOC: error path; one message.
                        format!("migration [{id}] was changed while it was resumed"),
                    )
                }
            });
        };
        let seal = self.seal(
            id,
            &checked,
            &prior,
            how,
            (record.clone(), generation),
            buckets,
        )?;
        let job = Job {
            role: Arc::clone(&self.role),
            aliases: Arc::clone(&self.aliases),
            store: Arc::clone(&self.store),
            base: self.base.clone(),
            node: self.node.clone(),
            ephemeral: self.ephemeral.clone(),
            source: checked.source,
            target: checked.target_info,
            matching: checked.matching,
            subset: checked.subset,
            kinds: checked.kinds,
            record: record.clone(),
            generation,
            seal,
            resumed,
            buckets,
            control,
            copies: Arc::clone(&self.copies),
            soon: Arc::clone(&self.soon),
        };
        let tuning = Tuning::of(&*values);
        let spawned = std::thread::Builder::new()
            .name("oss-migration".to_owned())
            .spawn(move || {
                let _leave = leave;
                runner::run(&job, &tuning);
            });
        if let Err(e) = spawned {
            // The closure, and with it the reservation, was dropped.
            let why = e.to_string();
            super::ended::never_ran(
                &*self.store,
                (&self.base, buckets),
                record,
                generation,
                &why,
            );
            return Err(unavailable(e));
        }
        Ok(Launched::Running)
    }

    /// The record a run of `checked` as migration `id` starts with, here;
    /// a resume keeps `was`'s generation until its run writes its own.
    pub(super) fn record_of(&self, id: &str, checked: &Start, was: Option<&Record>) -> Record {
        Record {
            id: id.to_owned(),
            source: checked.source.name.clone(),
            source_uuid: checked.source.uuid.clone(),
            target: checked.target.clone(),
            query: checked.query.clone(),
            wait_for_signal: checked.wait_for_signal.clone(),
            phase: Phase::Copying,
            reason: None,
            copied: 0,
            tail: 0,
            started_millis: crate::writer::now_millis(),
            // Where it runs from its first write, so a run whose node stops
            // before it copies anything is still known to have stopped.
            node: Some(self.node.clone()),
            ephemeral: Some(self.ephemeral.clone()),
            // A resume keeps the generation it was refused or ran under
            // until its run writes its own, so a refused resume is refused
            // again.
            seal: was.and_then(|w| w.seal),
            // A resume is a new run: an earlier cancel or signal was the
            // last run's, and its fence waits for a signal of its own.
            cancel_requested: false,
            signals: Vec::new(),
            attempts: 0,
            retry_at_millis: None,
            queued: false,
        }
    }

    /// Moves the target's seal for the run whose record is now `written`:
    /// on, sealing every earlier run into the target, for a start; from
    /// its last generation for a resume, which refuses a run that reached
    /// its cutover or was replaced. A refusal ends the record.
    fn seal(
        &self,
        id: &str,
        checked: &Start,
        prior: &Prior,
        how: Resume,
        (record, generation): (Record, u64),
        buckets: u32,
    ) -> Result<u64, RestError> {
        let uuid = &checked.target_info.uuid;
        let sealed = match prior {
            Prior::New | Prior::Dequeued(..) => seal::begin(&*self.store, &self.base, uuid).map(Ok),
            Prior::Resumed(was, _) => match was.seal {
                Some(was) => seal::resume(&*self.store, &self.base, uuid, was),
                // Refused before the record moved, in `resume`.
                None => Ok(Err("its run never named its seal generation".to_owned())),
            },
        };
        match sealed {
            Ok(Ok(seal)) => Ok(seal),
            Ok(Err(why)) => {
                // ALLOC: error path; one message.
                let why = format!("migration [{id}] cannot be resumed: {why}");
                super::ended::never_ran(
                    &*self.store,
                    (&self.base, buckets),
                    record,
                    generation,
                    &why,
                );
                Err(refuse(409, "illegal_state_exception", why))
            }
            Err(why) if matches!(prior, Prior::Dequeued(..)) => {
                // A queued start the store kept from its seal waits in the
                // queue again, as it was: it copied nothing.
                let mut back = record;
                back.queued = true;
                if !matches!(
                    record::swap(&*self.store, &self.base, generation, &back),
                    Ok(Some(_))
                ) {
                    super::ended::never_ran(
                        &*self.store,
                        (&self.base, buckets),
                        back,
                        generation,
                        &why,
                    );
                }
                Err(unavailable(why))
            }
            Err(why) => {
                // A retry the store kept from its seal waits again.
                let again = (how == Resume::Retry)
                    .then(|| {
                        super::adopt::retry_at(
                            &why,
                            record.attempts,
                            Tuning::of(&*self.cluster.live().current()).attempts,
                        )
                    })
                    .flatten();
                match again {
                    Some(at) => {
                        if super::ended::wait_again(
                            &*self.store,
                            (&self.base, buckets),
                            record,
                            generation,
                            (&why, at),
                        ) {
                            // The record names this node now: it resumes it.
                            self.soon.add(at, id);
                        }
                    }
                    None => super::ended::never_ran(
                        &*self.store,
                        (&self.base, buckets),
                        record,
                        generation,
                        &why,
                    ),
                }
                Err(unavailable(why))
            }
        }
    }
}

/// What a launch starts from.
pub(super) enum Prior {
    /// A new start.
    New,
    /// A queued start taking the slot reserved for it: its record, the
    /// record's generation, and the reservation.
    Dequeued(Record, u64, Arc<Control>),
    /// A resume of a record, at its generation.
    Resumed(Record, u64),
}

/// How a launch went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Launched {
    /// Its run runs here now.
    Running,
    /// It waits here for a free slot.
    Queued,
}
