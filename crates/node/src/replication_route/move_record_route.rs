//! `POST /_serverless/slot_moves/_record`, `POST
//! /_serverless/slot_moves/_record/_step` and `GET
//! /_serverless/slot_moves/_record`: a slot move's record on its source
//! (`docs/specs/serverless-clusters` AC-39), on routes no slot divert
//! places. [`super::move_record`] holds the rules; this module reads and
//! writes the registers.
//!
//! Cost: taking a move or stepping it is one GET of the open register and
//! one conditional PUT when it changes anything (none when it does not;
//! another GET and PUT a lost race); a step that ends the move writes it
//! ended there first, then creates the ended record (one conditional
//! create) and takes the entry out (one GET and one PUT more). Reading is
//! one GET (two for an ended move's id). Nothing runs between calls. The
//! ended record is made from the entry as the open register holds it, so
//! any call that finds an ended entry left there (a call stopped between
//! the steps) writes the same record and takes it out: a move never ends
//! unrecorded, and a run that lost its swap writes nothing.

use oss_blob::register::SwapOutcome;
use oss_format::Placement;
use oss_rest::{JSON, Request, Response, RestError};

use super::move_record::{
    self, Entry, MAX_OPEN_BYTES, Named, Refusal, Step, open_json, parse_open,
};
use super::{ReplicationService, refuse};
use crate::settings::clusters_live::Mapped;

/// The parameters the routes read.
pub(super) const PARAMS: &[&str] = &["lo", "hi", "target", "run", "id", "step"];
/// The tries at the open register when another call moved it first.
const TRIES: usize = 8;
/// The most bytes of an ended move's record.
const MAX_ENDED_BYTES: usize = 4 << 10;

fn move_refused(reason: String) -> RestError {
    refuse(409, "serverless_slot_move_exception", reason)
}

fn refusal(why: &Refusal, id: &str) -> RestError {
    let reason = why.reason(id);
    match why {
        Refusal::NotOpen => refuse(404, "resource_not_found_exception", reason),
        Refusal::BadRun => RestError::illegal_argument(reason),
        _ => move_refused(reason),
    }
}

pub(super) fn store_failed(e: impl std::fmt::Display) -> RestError {
    refuse(503, "serverless_slot_unavailable_exception", e.to_string())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn text<'a>(req: &Request<'a>, key: &str) -> Result<String, RestError> {
    req.param(key)
        // ALLOC: one value a request, bounded by the request line.
        .map(std::borrow::Cow::into_owned)
        // ALLOC: error path; one message.
        .ok_or_else(|| RestError::illegal_argument(format!("[{key}] is required")))
}

fn slot(req: &Request<'_>, key: &str) -> Result<u16, RestError> {
    text(req, key)?
        .parse::<u16>()
        .ok()
        .filter(|slot| *slot < oss_format::SLOTS)
        .ok_or_else(|| {
            // ALLOC: error path; one message.
            RestError::illegal_argument(format!("[{key}] is a slot below {}", oss_format::SLOTS))
        })
}

/// Whether every slot from `lo` to `hi` stands as `ok` says in `mapped`.
pub(super) fn span_stands(
    mapped: &Mapped,
    lo: u16,
    hi: u16,
    ok: impl Fn(&Placement<'_>) -> bool,
) -> bool {
    (lo..=hi).all(|s| mapped.map().place(s).is_some_and(|at| ok(&at)))
}

impl ReplicationService {
    /// The map this node read: 409 without one, 503 while it does not read.
    fn mapped(&self) -> Result<std::sync::Arc<Mapped>, RestError> {
        match self.live.routing() {
            None => Err(move_refused("this cluster has no slot map".to_owned())),
            Some(Err(why)) => Err(store_failed(why)),
            Some(Ok(mapped)) => Ok(mapped),
        }
    }

    fn open_key(&self) -> String {
        // ALLOC: one key a call.
        format!("{}slot-moves/open", self.base)
    }

    fn ended_key(&self, id: &str) -> String {
        // ALLOC: one key a call.
        format!("{}slot-moves/{id}", self.base)
    }

    /// The open moves and the register's generation (none before the first
    /// write): one GET.
    pub(super) fn read_open(&self) -> Result<(Vec<Entry>, Option<u64>), RestError> {
        // ALLOC: one buffer a call, MAX_OPEN_BYTES.
        let mut buf = vec![0u8; MAX_OPEN_BYTES];
        let Some(read) = self
            .store
            .read_register(&self.open_key(), &mut buf)
            .map_err(store_failed)?
        else {
            return Ok((Vec::new(), None));
        };
        let open = parse_open(buf.get(..read.len).unwrap_or_default()).map_err(store_failed)?;
        Ok((open, Some(read.generation)))
    }

    /// Writes `open` over `generation`: whether it applied.
    fn write_open(&self, open: &[Entry], generation: Option<u64>) -> Result<bool, RestError> {
        let body = open_json(open);
        if body.len() > MAX_OPEN_BYTES {
            return Err(store_failed("the open slot moves outgrow their register"));
        }
        let key = self.open_key();
        let outcome = match generation {
            None => self.store.create_register(&key, body.as_bytes()),
            Some(g) => self.store.swap_register(&key, g, body.as_bytes()),
        }
        .map_err(store_failed)?;
        Ok(matches!(outcome, SwapOutcome::Applied(_)))
    }

    /// Reads the open moves, changes them by `change`, and writes them
    /// when anything changed, asked again from a fresh read when another
    /// call moved them first. Ended moves found there get their records
    /// and are taken out on the way.
    pub(super) fn change_open<T>(
        &self,
        mut change: impl FnMut(&mut Vec<Entry>) -> Result<T, RestError>,
    ) -> Result<T, RestError> {
        for _ in 0..TRIES {
            let (mut open, generation) = self.read_open()?;
            let before = open_json(&open);
            for ended in move_record::take_ended(&mut open) {
                self.write_ended(&ended)?;
            }
            let done = change(&mut open)?;
            if open_json(&open) == before || self.write_open(&open, generation)? {
                return Ok(done);
            }
        }
        Err(store_failed(
            "the open slot moves kept changing under this call",
        ))
    }

    /// The ended move `id`, if its record was written: one GET.
    fn read_ended(&self, id: &str) -> Result<Option<Entry>, RestError> {
        // ALLOC: one buffer a call, MAX_ENDED_BYTES.
        let mut buf = vec![0u8; MAX_ENDED_BYTES];
        let Some(read) = self
            .store
            .read_register(&self.ended_key(id), &mut buf)
            .map_err(store_failed)?
        else {
            return Ok(None);
        };
        Entry::parse(buf.get(..read.len).unwrap_or_default())
            .map(Some)
            .map_err(store_failed)
    }

    /// `POST /_serverless/slot_moves/_record?lo=&hi=&target=&run=`: the run
    /// takes the move of the span to `target`, opening it when none is.
    pub(super) fn take_move(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (lo, hi) = (slot(req, "lo")?, slot(req, "hi")?);
        if lo > hi {
            return Err(RestError::illegal_argument("[lo] is at most [hi]"));
        }
        let (target, run) = (text(req, "target")?, text(req, "run")?);
        let mapped = self.mapped()?;
        let this = mapped.this();
        if target == this || mapped.origin(&target).is_none() {
            return Err(RestError::illegal_argument(
                "[target] is another cluster with an origin",
            ));
        }
        let named = Named {
            lo,
            hi,
            source: this,
            target: &target,
            run: &run,
        };
        let epoch = mapped.map().epoch();
        let from_here = span_stands(&mapped, lo, hi, |at| {
            at.owner == this && at.target.is_none_or(|t| t == target)
        });
        let now = now_ms();
        let entry = self.change_open(|open| {
            let (i, new) = move_record::take(open, &named, epoch, now)
                // ALLOC: error path; one id.
                .map_err(|why| refusal(&why, &format!("{lo}-{hi}-{target}")))?;
            if new && !from_here {
                return Err(move_refused(format!(
                    "slots {lo}-{hi} are not all this cluster's, moving nowhere else, as this node's map reads"
                )));
            }
            // ALLOC: one entry a request.
            open.get(i).cloned().ok_or_else(|| store_failed("a taken move vanished"))
        })?;
        resp.send(200, JSON, entry.to_json().as_bytes())
    }

    /// `POST /_serverless/slot_moves/_record/_step?id=&run=&step=`: the
    /// run moves its move to `step`. `frozen` waits until this node's map
    /// freezes the span to its target (or gave it to the target already),
    /// `flipped` until it gives the target the span, `called_off` until it
    /// gives the source the span back (409, asked again); `calling_off`
    /// waits until the source owns every slot of it, so a span the target
    /// owns is never called off. An ended move leaves
    /// the open register for its own record; a step asked again after its
    /// answer was lost is answered from that record.
    pub(super) fn step_move(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (id, run, name) = (text(req, "id")?, text(req, "run")?, text(req, "step")?);
        let next = Step::of(&name)
            // ALLOC: error path; one message.
            .ok_or_else(|| RestError::illegal_argument(format!("[step] [{name}] is no step")))?;
        let mapped = self.mapped()?;
        let now = now_ms();
        let moved = self.change_open(|open| {
            let Some(entry) = open.iter().find(|e| e.id() == id) else {
                return Ok(None);
            };
            // A stale run is told so before the map is judged.
            if entry.run != run {
                // ALLOC: error path; one run id.
                return Err(refusal(&Refusal::Taken(entry.run.clone()), &id));
            }
            self.check_map(&mapped, entry, next)?;
            move_record::step(open, &id, &run, next, mapped.map().epoch(), now)
                .map(Some)
                .map_err(|why| refusal(&why, &id))
        })?;
        let entry = match moved {
            Some(entry) => {
                if entry.step == Step::Flipped {
                    self.retire_job.poke();
                }
                if entry.step.ends() {
                    // Its record, then out of the open moves.
                    self.change_open(|_| Ok(()))?;
                }
                entry
            }
            None => match self.read_ended(&id)? {
                Some(ended) if ended.run == run && ended.step == next => ended,
                _ => return Err(refusal(&Refusal::NotOpen, &id)),
            },
        };
        resp.send(200, JSON, entry.to_json().as_bytes())
    }

    /// Refuses a step this node's map does not show yet.
    fn check_map(&self, mapped: &Mapped, entry: &Entry, next: Step) -> Result<(), RestError> {
        let (source, target) = (entry.source.as_str(), entry.target.as_str());
        let shown = match next {
            // Frozen, or flipped already: a run stopped after the flip
            // brings its record through the freeze it missed.
            Step::Frozen => span_stands(mapped, entry.lo, entry.hi, |at| {
                (at.owner == source && at.target == Some(target) && at.frozen) || at.owner == target
            }),
            // The target owns the span, whatever came after the flip.
            Step::Flipped => span_stands(mapped, entry.lo, entry.hi, |at| at.owner == target),
            // A move is called off only while the source still owns it.
            Step::CallingOff => span_stands(mapped, entry.lo, entry.hi, |at| at.owner == source),
            Step::CalledOff => span_stands(mapped, entry.lo, entry.hi, |at| {
                at.owner == source && at.target.is_none()
            }),
            _ => true,
        };
        if shown {
            return Ok(());
        }
        Err(move_refused(format!(
            "this node's map does not show slot move [{}] {} yet",
            entry.id(),
            next.name()
        )))
    }

    /// Writes an ended move's own record, once: one conditional create. A
    /// record already there must be this one, written by an earlier call
    /// from the same entry; any other answers 503, and keeps answering it
    /// for every change of the open moves until an administrator mends
    /// the registers.
    fn write_ended(&self, entry: &Entry) -> Result<(), RestError> {
        let body = entry.to_json();
        let outcome = self
            .store
            .create_register(&self.ended_key(&entry.id()), body.as_bytes())
            .map_err(store_failed)?;
        if matches!(outcome, SwapOutcome::Applied(_)) {
            return Ok(());
        }
        match self.read_ended(&entry.id())? {
            Some(held) if held == *entry => Ok(()),
            // ALLOC: error path; one message.
            _ => Err(store_failed(format!(
                "slot move [{}] has another ended record",
                entry.id()
            ))),
        }
    }

    /// `POST /_serverless/slot_moves/_record/_acknowledge?id=`: an
    /// administrator takes a move that ended retired with names left out of
    /// the open register, writing its ended record first; health stops
    /// warning of it. Asked again once it is out, it answers the ended
    /// record. A move still open, or ended leaving nothing (its record
    /// written), answers 409; no such move, 404.
    pub(super) fn acknowledge(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = text(req, "id")?;
        let taken = self.change_open(|open| {
            let Some(i) = open.iter().position(|e| e.id() == id) else {
                return Ok(None);
            };
            let entry = open
                .get(i)
                .cloned()
                .ok_or_else(|| store_failed("a move vanished"))?;
            if !entry.kept() {
                return Err(move_refused(format!(
                    "slot move [{id}] is {}; only a move retired with names left is acknowledged",
                    entry.step.name()
                )));
            }
            self.write_ended(&entry)?;
            open.remove(i);
            Ok(Some(entry))
        })?;
        let entry = match taken {
            Some(entry) => entry,
            None => match self.read_ended(&id)? {
                Some(ended) if ended.kept() => ended,
                Some(ended) => {
                    return Err(move_refused(format!(
                        "slot move [{id}] ended {} leaving nothing to acknowledge",
                        ended.step.name()
                    )));
                }
                None => return Err(refusal(&Refusal::NotOpen, &id)),
            },
        };
        resp.send(200, JSON, entry.to_json().as_bytes())
    }

    /// `GET /_serverless/slot_moves/_record[?id=]`: the open moves, or the
    /// move `id`, open or ended.
    pub(super) fn read_moves(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (mut open, _) = self.read_open()?;
        let Some(id) = req.param("id") else {
            // An ended entry not yet taken out is no open move; a kept one
            // is listed, since it holds a place until acknowledged.
            open.retain(|e| !e.step.ends() || e.kept());
            return resp.send(200, JSON, open_json(&open).as_bytes());
        };
        let entry = match open.into_iter().find(|e| e.id() == id) {
            Some(entry) => entry,
            None => self
                .read_ended(&id)?
                .ok_or_else(|| refusal(&Refusal::NotOpen, &id))?,
        };
        resp.send(200, JSON, entry.to_json().as_bytes())
    }
}
