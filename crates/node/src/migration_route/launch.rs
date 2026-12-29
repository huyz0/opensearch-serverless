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
use crate::writer::migrate::bucket;
use crate::writer::migrate::record::{self, Phase, Record};
use crate::writer::migrate::seal;
use crate::writer::migrate::settings::MAX_RUNNING;

/// The start body a record was started with.
fn body_of(record: &Record) -> Vec<u8> {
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
        self.launch(&id, checked, Some((record, at)), how)
    }

    /// Why migration `id`, as `record` holds it, cannot be resumed here: a
    /// run cut over, or one still running. A run in `copying` or
    /// `catching_up` resumes once no live lease names its process (it
    /// stopped without writing its end); a late write of that process is
    /// refused by the seal the resume moves on, and its record writes by
    /// the record's compare-and-swap.
    fn not_resumable(&self, id: &str, record: &Record) -> Option<String> {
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
    /// new one, or a resume of `resume`, the record and its generation.
    pub(super) fn launch(
        &self,
        id: &str,
        checked: Start,
        resume: Option<(Record, u64)>,
        how: Resume,
    ) -> Result<(), RestError> {
        self.cluster.read().map_err(unavailable)?;
        let values = self.cluster.live().current();
        let max = MAX_RUNNING.get(&*values).unwrap_or(MAX_RUNNING.default());
        let control = Arc::new(Control::new(
            &checked.source.uuid,
            &checked.target_info.uuid,
            checked.wait_for_signal.as_deref(),
        ));
        {
            // Reserved before the record is written, so two starts racing on
            // one index (as source or target) cannot both run.
            let mut running = self.running();
            if i64::try_from(running.len()).unwrap_or(i64::MAX) >= max {
                return Err(refuse(
                    429,
                    "rejected_execution_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "{max} migrations already run on this node ({})",
                        MAX_RUNNING.key()
                    ),
                ));
            }
            if let Some(other) = running.iter().find(|(_, c)| c.overlaps(&control)) {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "migration [{}] already reads or writes one of these indices",
                        other.0
                    ),
                ));
            }
            running.insert(id.to_owned(), Arc::clone(&control));
        }
        let leave = Leave {
            running: Arc::clone(&self.running),
            id: id.to_owned(),
        };
        // Counted once the start is reserved, so a start refused for the
        // running limit or an overlap opens no target shard. A resume's
        // target holds what its earlier run copied.
        if resume.is_none() {
            match start::target_held(&self.role, &checked.target_info) {
                Ok(0) => {}
                Ok(held) => {
                    return Err(RestError::illegal_argument(format!(
                        "target [{}] is not empty, it holds {held} documents: a migration copies \
                         into an empty index; delete and create it again, or name another",
                        checked.target
                    )));
                }
                Err(e) => return Err(unavailable(e)),
            }
        }
        let record = Record {
            id: id.to_owned(),
            source: checked.source.name.clone(),
            source_uuid: checked.source.uuid.clone(),
            target: checked.target,
            query: checked.query,
            wait_for_signal: checked.wait_for_signal,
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
            seal: resume.as_ref().and_then(|(was, _)| was.seal),
            // A resume is a new run: an earlier cancel or signal was the
            // last run's, and its fence waits for a signal of its own.
            cancel_requested: false,
            signals: Vec::new(),
            // A retry is an attempt, a takeover goes on with the count, and
            // a resume asked for starts it again.
            attempts: match (&resume, how) {
                (Some((was, _)), Resume::Retry) => was.attempts.saturating_add(1),
                (Some((was, _)), Resume::TakeOver) => was.attempts,
                _ => 0,
            },
            retry_at_millis: None,
        };
        // The run is registered in its bucket before its record exists, so
        // a node walking the buckets never misses a run that has one.
        let buckets = self.bucket_count()?;
        let entry = bucket::Entry {
            id: id.to_owned(),
            kind: bucket::Kind::Migration,
            source: record.source.clone(),
            target: record.target.clone(),
            state: bucket::State::Active,
            started_millis: record.started_millis,
            runner: Some((self.node.clone(), self.ephemeral.clone())),
        };
        // A resume's entry is made this run's.
        bucket::put(&*self.store, &self.base, buckets, &entry).map_err(unavailable)?;
        // The record is this run's first, by a conditional write, so two
        // starts, or two resumes, never both move the seal.
        let written = match &resume {
            None => record::create(&*self.store, &self.base, &record),
            Some((_, at)) => record::swap(&*self.store, &self.base, *at, &record),
        };
        let Some(generation) = written.map_err(unavailable)? else {
            // The entry put above names this start; the record names the
            // run that won it.
            super::ended::restore_entry(&*self.store, (&self.base, buckets), id);
            return Err(match resume {
                None => exists(id),
                Some(_) => refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!("migration [{id}] was changed while it was resumed"),
                ),
            });
        };
        // Once the record is this run's, every earlier run into the target
        // is sealed, so one this replaces writes no more into it. A resume
        // also refuses a run that reached its cutover or was replaced.
        let uuid = &checked.target_info.uuid;
        let sealed = match &resume {
            None => seal::begin(&*self.store, &self.base, uuid).map(Ok),
            Some((was, _)) => match was.seal {
                Some(was) => seal::resume(&*self.store, &self.base, uuid, was),
                // Refused before the record moved, in `resume`.
                None => Ok(Err("its run never named its seal generation".to_owned())),
            },
        };
        let seal = match sealed {
            Ok(Ok(seal)) => seal,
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
                return Err(refuse(409, "illegal_state_exception", why));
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
                return Err(unavailable(why));
            }
        };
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
            resumed: resume.is_some(),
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
        Ok(())
    }
}
