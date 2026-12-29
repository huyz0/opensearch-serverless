//! One source shard's part of a migration, on the node that writes it
//! (ADR 0220 item 4): pin the shard's records in this node's log, copy the
//! live documents of a commit taken after the pin through the subset rule,
//! then read the pinned tail past that commit in rounds until few records
//! are left. The fence and cutover come after, from the caller.
//!
//! Every record past the commit is in the tail because the pin was taken
//! first, and every state the copy reads is at most the commit, so a
//! document is never missed; one seen twice is written at the same version
//! and the target keeps the newer.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_format::ShardKey;
use oss_writer::bulk::{IndexInfo, Op};
use oss_writer::index::scan_live;
use oss_writer::log::{PinId, PinLapsed, Position};
use oss_writer::split::read_shard_tail;

use super::super::slot::ShardSlot;
use super::super::{WriterRole, lock};
use super::guard::{Guard, Migrating};
use super::plan::{Change, plan};
use super::sink::{PAST_DEADLINE, Sink};
use super::subset::{Kind, Subset};

/// What one shard's copy is asked to do.
pub struct ShardJob<'a> {
    /// The source index.
    pub index: &'a IndexInfo,
    /// The source shard.
    pub shard: u32,
    /// The target index's name.
    pub target: &'a str,
    /// The subset; none copies every document.
    pub subset: Option<&'a Subset>,
    /// How the target compares each field the subset names.
    pub kinds: &'a dyn Fn(&str) -> Option<Kind>,
    /// This node's id, which its own log reader is fenced by.
    pub node: &'a str,
    /// The most operations, and source bytes, of one bulk.
    pub bulk: (usize, usize),
    /// The pin's time and blob bound.
    pub pin: (Duration, u64),
    /// Records left unread below which the shard has converged, and the
    /// most tail rounds before it gives up.
    pub converge: (u64, u64),
}

/// A shard that converged: still pinned until [`WriterRole::migrate_unpin`].
pub struct Converged {
    /// Keeps the source's shards open here until the migration drops it.
    _migrating: Migrating,
    /// The shard's slot here.
    pub(in crate::writer) slot: Arc<Mutex<ShardSlot>>,
    /// The shard's key in the node log.
    pub log_key: ShardKey,
    /// The slot's term when the copy began: a slot at another term was
    /// let go and opened again, and its records since are not all here.
    pub term: i64,
    /// The pin keeping its records.
    pub pin: PinId,
    /// The commit's checkpoint: records at or below it were copied.
    pub through: i64,
    /// Where the next tail read starts.
    pub end: Option<Position>,
    /// Documents the copy handed to the subset rule.
    pub copied: u64,
    /// Tail records handed to the subset rule.
    pub tail: u64,
    /// Tail rounds read.
    pub rounds: u64,
}

/// Collects operations into bulks of at most `max` operations and `bytes`.
struct Batch<'s> {
    sink: &'s mut dyn Sink,
    ops: Vec<Op>,
    bytes: usize,
    max: (usize, usize),
}

impl Batch<'_> {
    fn push(&mut self, op: Op) -> Result<(), String> {
        self.bytes = self.bytes.saturating_add(op.source.len());
        self.ops.push(op);
        if self.ops.len() >= self.max.0 || self.bytes >= self.max.1 {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if !self.ops.is_empty() {
            self.sink.write(&self.ops)?;
            self.ops.clear();
            self.bytes = 0;
        }
        Ok(())
    }
}

impl WriterRole {
    /// Pins, copies and catches up one source shard, as the module says.
    /// On success the pin is kept for the fence; on failure it is let go.
    ///
    /// # Errors
    ///
    /// A shard on the quorum log (no pin), one already pinned (a split or
    /// another migration), the copy or a tail read failing, the target
    /// refusing a write, or a shard that did not converge in its rounds.
    pub fn migrate_converge(
        &self,
        job: &ShardJob<'_>,
        sink: &mut dyn Sink,
    ) -> Result<Converged, String> {
        if job.index.quorum_logged {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}][{}] is on the quorum write log: it cannot be migrated yet",
                job.index.name, job.shard
            ));
        }
        self.still_held(job)?;
        // Counted before the open: the shard stays open, unmoved, until the
        // migration lets go of it.
        let migrating = self.splits.guards.migrating(&job.index.uuid);
        let slot = self
            .slot_or_open(job.index, job.shard)
            .map_err(|e| e.reason)?;
        let (log_key, term) = {
            let held = lock(&slot);
            if held.ebs() {
                // ALLOC: error path; one message.
                return Err(format!(
                    "[{}][{}] is on node disks: it cannot be migrated yet",
                    job.index.name, job.shard
                ));
            }
            (held.key().clone(), held.term())
        };
        let pin = self
            .committer
            .s3()
            .pin(&log_key, job.pin.0, job.pin.1)
            // ALLOC: error path; one message.
            .ok_or_else(|| {
                format!(
                    "[{}][{}] is pinned already: a split or another migration runs",
                    job.index.name, job.shard
                )
            })?;
        match self.copy_and_converge(job, sink, &slot, (&log_key, pin, term)) {
            Ok((through, end, copied, tail, rounds)) => Ok(Converged {
                _migrating: migrating,
                slot,
                log_key,
                term,
                pin,
                through,
                end,
                copied,
                tail,
                rounds,
            }),
            Err(e) => {
                self.committer.s3().unpin(&log_key, pin);
                Err(e)
            }
        }
    }

    /// Lets go of a converged shard's pin.
    pub fn migrate_unpin(&self, converged: &Converged) {
        self.committer.s3().unpin(&converged.log_key, converged.pin);
    }

    /// Reads `converged`'s tail past where it ended into `sink`: one round.
    /// The records read, and where the next round starts.
    ///
    /// # Errors
    ///
    /// The shard was let go here, the pin lapsed, a log read failed, or
    /// the target refused a write.
    pub fn migrate_tail_round(
        &self,
        job: &ShardJob<'_>,
        sink: &mut dyn Sink,
        converged: &mut Converged,
    ) -> Result<u64, String> {
        let (end, n) = self.tail_round(
            job,
            sink,
            (&converged.slot, converged.term),
            (&converged.log_key, converged.pin),
            (converged.end, converged.through),
        )?;
        converged.end = end;
        converged.tail = converged.tail.saturating_add(n);
        converged.rounds = converged.rounds.saturating_add(1);
        Ok(n)
    }

    fn copy_and_converge(
        &self,
        job: &ShardJob<'_>,
        sink: &mut dyn Sink,
        slot: &Arc<Mutex<ShardSlot>>,
        (log_key, pin, term): (&ShardKey, PinId, i64),
    ) -> Result<(i64, Option<Position>, u64, u64, u64), String> {
        // The commit is taken after the pin, under the slot's lock: every
        // record above its sequence numbers landed after the pin.
        // Quiet first: a group applied to the engine but not yet in the log
        // could still fail and never be acknowledged, so the copy waits for
        // every group in flight to land.
        let (snapshot, through) = {
            let (mut held, quiet) = super::super::pipelined::quiet_slot(slot);
            // QUIESCED: no group is in flight, every applied write is in the log.
            let through = held.max_seq_no();
            let (snapshot, ..) = held.snapshot()?;
            drop(held);
            drop(quiet);
            (snapshot, through)
        };
        let mut batch = Batch {
            sink,
            // ALLOC: one bulk of operations, bounded by job.bulk.
            ops: Vec::new(),
            bytes: 0,
            max: job.bulk,
        };
        let copied = scan_live(&snapshot, |doc| {
            let source = std::str::from_utf8(doc.source)
                // ALLOC: error path; one message.
                .map_err(|_| format!("[{}] has a source that is not UTF-8", doc.id))?;
            let op = plan(
                &Change {
                    id: doc.id,
                    routing: doc.routing,
                    source: Some(source),
                    seq_no: doc.seq_no,
                },
                job.subset,
                job.kinds,
                job.target,
            )?;
            // A document outside the subset is not written by the copy: the
            // target never held it. Only the tail turns one leaving into a delete.
            if job.subset.is_some() && op.action.kind == oss_writer::bulk::Kind::Delete {
                return Ok(());
            }
            batch.push(op)
        })?;
        batch.flush()?;
        drop(snapshot);
        let mut end = None;
        let mut tail = 0u64;
        let mut rounds = 0u64;
        loop {
            let (next, n) = self.tail_round(
                job,
                batch.sink,
                (slot, term),
                (log_key, pin),
                (end, through),
            )?;
            end = next;
            tail = tail.saturating_add(n);
            rounds = rounds.saturating_add(1);
            if n <= job.converge.0 {
                return Ok((through, end, copied, tail, rounds));
            }
            if rounds >= job.converge.1 {
                // ALLOC: error path; one message.
                return Err(format!(
                    "[{}][{}] did not converge in {rounds} tail rounds",
                    job.index.name, job.shard
                ));
            }
        }
    }

    /// Reads the shard's tail past `after` into `sink`, once the shard is
    /// still this node's: `slot` not let go (released, failed, asleep or
    /// moved), under a standing lease. A shard let go here, or a lease
    /// run out, stops the run now rather than reading a log that may no
    /// longer get the shard's writes. A slot opened again is a new slot,
    /// so the one the copy began with reads as released. Once the round's
    /// writes landed in the target, the pin advances past what it read:
    /// those records are let go of, and the pin's bounds count again, so
    /// they bound the gap between two rounds (the copy being the first). A
    /// round that fails does not advance, and the next one reads its
    /// records again.
    fn tail_round(
        &self,
        job: &ShardJob<'_>,
        sink: &mut dyn Sink,
        (slot, term): (&Arc<Mutex<ShardSlot>>, i64),
        (log_key, pin): (&ShardKey, PinId),
        (after, through): (Option<Position>, i64),
    ) -> Result<(Option<Position>, u64), String> {
        self.still_mine(job, &lock(slot), term)?;
        let held = self
            .committer
            .s3()
            .pinned_runs(log_key, pin)
            .map_err(|lapsed| lapse_reason(job, lapsed))?;
        let own = self.committer.s3().own_reader(job.node);
        let mut batch = Batch {
            sink,
            // ALLOC: one bulk of operations, bounded by job.bulk.
            ops: Vec::new(),
            bytes: 0,
            max: job.bulk,
        };
        let mut n = 0u64;
        let end = read_shard_tail(&own, &held, log_key, after, through, |record| {
            let op = plan(
                &Change {
                    id: record.id(),
                    routing: record.routing(),
                    source: (!record.is_deletion()).then(|| record.source()),
                    seq_no: record.seq_no(),
                },
                job.subset,
                job.kinds,
                job.target,
            )
            .map_err(oss_writer::split::TailError::Refused)?;
            n = n.saturating_add(1);
            batch
                .push(op)
                .map_err(oss_writer::split::TailError::Refused)
        })
        .map_err(|e| e.to_string())?;
        batch.flush()?;
        let end = end.or(after);
        self.committer
            .s3()
            .advance_pin(log_key, pin, end)
            .map_err(|lapsed| lapse_reason(job, lapsed))?;
        Ok((end, n))
    }
}

/// How a shard's fence ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Fenced {
    /// The cutover ran with every record of the shard in the target.
    CutOver {
        /// Records the final round read.
        last: u64,
        /// How long the shard's writes were held.
        held_millis: u64,
    },
    /// The hold passed its bound before the cutover: the writes went on into
    /// the source, nothing was cut over, and the shard can try again.
    TooLong,
}

impl WriterRole {
    /// Holds `converged`'s writes, reads the rest of its tail into `sink`,
    /// and runs `cutover` (lent the sink) while they are held, all before
    /// `deadline`; then sets `guard` on the source and lets the writes go, so the
    /// held writes, and later ones, go where the subset rule sends them.
    ///
    /// The guard covers the whole index on this node: a caller fences every
    /// source shard together, each one's `cutover` fencing the next and the
    /// last moving the aliases, so no shard is copied or tailed once the
    /// guard sends its writes to the target. `CutOver` leaves the pin held
    /// for [`WriterRole::migrate_unpin`].
    ///
    /// # Errors
    ///
    /// The shard was let go while held (another node may have written it),
    /// the tail read or a target write failed, or `cutover` failed: the
    /// migration stops before or at its commit point.
    pub fn migrate_fence(
        &self,
        job: &ShardJob<'_>,
        sink: &mut dyn Sink,
        converged: &mut Converged,
        deadline: std::time::Instant,
        guard: &Arc<Guard>,
        cutover: &mut dyn FnMut(&mut dyn Sink) -> Result<(), String>,
    ) -> Result<Fenced, String> {
        let slot = Arc::clone(&converged.slot);
        let (held, quiet) = super::super::pipelined::quiet_slot(&slot);
        let holding = std::time::Instant::now();
        let term = converged.term;
        self.still_mine(job, &held, term)?;
        // The slot's lock is let go so the tail read and the target's writes
        // (perhaps to a shard on this node) can run; the pipeline stays quiet.
        drop(held);
        sink.set_deadline(Some(deadline));
        let last = self.migrate_tail_round(job, sink, converged);
        sink.set_deadline(None);
        let last = match last {
            Err(e) if e == PAST_DEADLINE => None,
            other => Some(other?),
        };
        let Some(last) = last.filter(|_| std::time::Instant::now() < deadline) else {
            drop(quiet);
            return Ok(Fenced::TooLong);
        };
        // Taken by no one while it was quiet: a takeover or a lapsed lease
        // would leave records this node's log never saw.
        self.still_mine(job, &lock(&slot), term)?;
        cutover(sink)?;
        self.splits.guards.add(&job.index.uuid, Arc::clone(guard));
        let held_millis = u64::try_from(holding.elapsed().as_millis()).unwrap_or(u64::MAX);
        drop(quiet);
        Ok(Fenced::CutOver { last, held_millis })
    }
}

impl WriterRole {
    /// Whether index `uuid` is migrating or guarded here: its shards are
    /// kept from sleep, eviction and hand-back.
    pub fn migration_holds(&self, uuid: &str) -> bool {
        self.splits.guards.holds(uuid)
    }

    /// Refuses a migration step while this node's lease is not standing.
    fn still_held(&self, job: &ShardJob<'_>) -> Result<(), String> {
        if self.lease_standing() {
            return Ok(());
        }
        // ALLOC: error path; one message.
        Err(format!(
            "[{}][{}]: this node's lease ran out while it was migrated",
            job.index.name, job.shard
        ))
    }

    /// Refuses the fence unless `held` is still this node's open slot of the
    /// shard, at `term`, under a standing lease.
    fn still_mine(&self, job: &ShardJob<'_>, held: &ShardSlot, term: i64) -> Result<(), String> {
        self.still_held(job)?;
        if held.released()
            || held.failed()
            || held.asleep()
            || held.moved_to().is_some()
            || held.term() != term
        {
            return Err(let_go(job));
        }
        Ok(())
    }
}

/// Why a run stops when the pin of `job`'s shard lapsed, naming the
/// setting whose bound it passed.
fn lapse_reason(job: &ShardJob<'_>, lapsed: PinLapsed) -> String {
    let (index, shard) = (&job.index.name, job.shard);
    // ALLOC: error path; one message.
    match lapsed {
        PinLapsed::Time(ttl) => format!(
            "[{index}][{shard}]: the pin on its log records passed its time between two \
             reads of its tail (the copy being the first), [{}] ({} ms), so records it kept \
             may be gone; raise the setting, or copy in less time (fewer documents a shard)",
            super::settings::PIN_MILLIS.key(),
            ttl.as_millis()
        ),
        PinLapsed::Blobs(max) => format!(
            "[{index}][{shard}]: the pin on its log records passed its blob bound between \
             two reads of its tail (the copy being the first), [{}] ({max}), so records it \
             kept may be gone; raise the setting, or migrate while the node takes fewer writes",
            super::settings::MAX_PINNED_BLOBS.key()
        ),
        PinLapsed::Unpinned | PinLapsed::Replaced => format!("[{index}][{shard}]: {lapsed}"),
    }
}

/// Why a run stops when `job`'s shard is no longer this node's.
fn let_go(job: &ShardJob<'_>) -> String {
    // ALLOC: error path; one message.
    format!(
        "[{}][{}] was let go while it was migrated",
        job.index.name, job.shard
    )
}
