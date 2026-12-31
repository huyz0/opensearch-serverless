//! Splits a unit this node writes into two halves, under writes (ADR 0110).
//!
//! 1. The unit is held here and pinned in the node log, so every record
//!    past the commit the halves are built from stays readable.
//! 2. The unit's published commit is restored and what each half keeps
//!    decided; then the split is reserved in the descriptor by CAS: its
//!    halves may open, and a node that opens the unit drops it.
//! 3. The halves are built, opened here, and given the unit's tail; then
//!    the unit's writes are held back, the rest of the tail is read, and
//!    the halves are published again.
//! 4. The layout is switched by CAS, its commit point. A switch that does
//!    not land leaves the unit as it was and the halves are let go.
//! 5. The unit is let go; its waiting writes, and for a window every write
//!    routed by the old layout, are re-planned onto the halves here.

use std::sync::{Arc, Mutex};

use oss_cluster::routing::{Split, UnitLayout};
use oss_format::ShardKey;
use oss_writer::bulk::IndexInfo;
use oss_writer::index::MergeGate;
use oss_writer::index::knn::WriterFormat;
use oss_writer::log::Position;
use oss_writer::mapping::Mapping;
use oss_writer::split::{Half, SplitIndex, build_with_format, read_tail};

use super::super::publishing::Publishing;
use super::super::slot::ShardSlot;
use super::super::{Key, WriterRole, lock, now_millis, pipelined::quiet_slot};
use super::context::{SplitContext, SplitDone, Unbounded};
use super::layout_cas::{Swapped, swap_layout};

/// How long the unit's pin may keep its records: past it the split fails
/// rather than hold the node log open.
const PIN_TTL: std::time::Duration = std::time::Duration::from_secs(1800);

/// The most log blobs the node may write while the pin keeps the unit's
/// records: past it the split fails.
const PIN_MAX_BLOBS: u64 = 1 << 20;

/// The copy buffer the build restores the unit's commit through.
const COPY_BUFFER: usize = 1 << 20;

/// Why a split was refused while another runs on this node.
pub(super) const RUNNING: &str = "a split is running on this node already";

/// The halves opened here, with their slots.
pub(super) struct Halves {
    left: Arc<Mutex<ShardSlot>>,
    right: Arc<Mutex<ShardSlot>>,
}

impl WriterRole {
    /// Splits unit `unit` of `index` into two halves this node then writes,
    /// as the module says.
    ///
    /// # Errors
    ///
    /// Why the split was not made: the unit is not a live unit of an
    /// adaptive index, a split of the index is pending, the build or a
    /// publish failed, or the switch did not land. The layout is then the
    /// one before, unless the switch's answer was lost, when the unit is
    /// let go so its next write reads the layout again.
    pub fn split_unit(
        &self,
        ctx: &SplitContext,
        index: &IndexInfo,
        unit: u32,
    ) -> Result<SplitDone, String> {
        self.split_unit_as(ctx, index, unit, false)
    }

    /// [`Self::split_unit`]; with `whole_halves`, a split that would leave
    /// a half with no document is declined before it is reserved or either
    /// half written: the unit's documents sit under routing values one half
    /// covers, and the other half would be past the size again at once.
    pub(super) fn split_unit_as(
        &self,
        ctx: &SplitContext,
        index: &IndexInfo,
        unit: u32,
        whole_halves: bool,
    ) -> Result<SplitDone, String> {
        if index.quorum_logged {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}][{unit}] {}",
                index.name,
                super::super::committers::NO_EBS_SPLIT
            ));
        }
        let publishing = self
            .publishing
            .as_ref()
            .ok_or("this node does not publish: it cannot split")?;
        // One split a node at a time: its buffers and scratch are bounded so.
        let _running = match ctx.running.try_lock() {
            Ok(running) => running,
            // A split that panicked holds nothing now.
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(RUNNING.to_owned()),
        };
        // Nothing is opened or written for an index that does not split.
        let (layout, mapping, format) = ctx.read(index)?;
        if !layout.units().iter().any(|u| u.id == unit) {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}][{unit}] is not a live unit of the index",
                index.name
            ));
        }
        let parent = self.slot_or_open(index, unit).map_err(|e| e.reason)?;
        let (log_key, ebs, sealed) = {
            let slot = lock(&parent);
            (slot.key().clone(), slot.ebs(), slot.sealed())
        };
        // The slot's marks decide as well as the index the caller gave; a
        // sealed unit's halves would take writes it refuses.
        if ebs || sealed {
            let why = if sealed {
                "is sealed for a move"
            } else {
                super::super::committers::NO_EBS_SPLIT
            };
            // ALLOC: error path; one message.
            return Err(format!("[{}][{unit}] {why}", index.name));
        }
        let pin = self
            .committer
            .s3()
            .pin(&log_key, PIN_TTL, PIN_MAX_BLOBS)
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("[{}][{unit}] is splitting already", index.name))?;
        let done = self.split_pinned(
            ctx,
            publishing,
            (index, &layout, &mapping, format),
            (unit, &log_key, whole_halves),
            &parent,
        );
        self.committer.s3().unpin(&log_key, pin);
        let (done, last) = done?;
        // The halves' commits hold every record of the unit the log kept.
        if let Some(at) = last {
            self.committer.s3().on_published(&log_key, at);
        }
        self.committer.s3().forget(&log_key);
        Ok(done)
    }

    fn split_pinned(
        &self,
        ctx: &SplitContext,
        publishing: &Publishing,
        (index, layout, mapping, format): (&IndexInfo, &UnitLayout, &Mapping, WriterFormat),
        (unit, log_key, whole_halves): (u32, &ShardKey, bool),
        parent: &Arc<Mutex<ShardSlot>>,
    ) -> Result<(SplitDone, Option<Position>), String> {
        // ALLOC: one key a split.
        let key: Key = (index.uuid.clone(), unit);
        // The build reads the register: what the unit owes is published.
        let owed = lock(parent).acked_seq_no();
        if publishing.unpublished(&key, owed) {
            self.publish_and_note(publishing, &key, &index.name, parent)?;
        }
        // Planned from the layout just read; reserved once the build knows
        // what each half keeps, before either is written.
        let split = layout.plan_split(unit).map_err(|e| e.to_string())?;
        // Hibernation, hand-back and eviction leave the unit and its halves
        // be until the split ends.
        let _moving = self.splits.moving(&index.uuid, &split);
        let mut reserved = false;
        let mut admit = |left: u64, right: u64| {
            self.admit(ctx, index, split, whole_halves, (left, right))?;
            reserved = true;
            Ok(())
        };
        let scratch = std::env::temp_dir().join(format!(
            // ALLOC: one path a split.
            "oss-split-{}-{unit}-{}",
            index.uuid,
            now_millis()
        ));
        let built = std::fs::create_dir_all(&scratch)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                // ALLOC: one copy buffer a split, COPY_BUFFER.
                let mut copy = vec![0u8; COPY_BUFFER];
                let gate: &dyn MergeGate = match self.merging.get() {
                    Some((_, gate)) => gate.as_ref(),
                    None => &Unbounded,
                };
                let at = SplitIndex {
                    name: &index.name,
                    uuid: &index.uuid,
                };
                build_with_format(
                    (&ctx.store, ctx.descriptors.shard_registers().as_ref()),
                    &ctx.base,
                    at,
                    layout,
                    split,
                    (mapping, format),
                    &scratch,
                    &mut copy,
                    gate,
                    now_millis(),
                    &mut admit,
                )
                .map_err(|e| e.to_string())
            });
        let _ = std::fs::remove_dir_all(&scratch);
        let built = match built {
            Ok(built) => built,
            // Declined or failed before the reserve: nothing to undo.
            Err(e) if !reserved => return Err(e),
            Err(e) => return Err(self.abandon(ctx, index, split, None, &e)),
        };
        let halves = match self.open_halves(index, split) {
            Ok(halves) => halves,
            Err(e) => return Err(self.abandon(ctx, index, split, None, &e)),
        };
        let fail = |e: String| self.abandon(ctx, index, split, Some(&halves), &e);
        // Phase one, under writes: the tail so far.
        let (end, first) = self
            .replay_tail(ctx, log_key, None, built.checkpoint, split, &halves)
            .map_err(fail)?;
        self.publish_halves(publishing, index, split, &halves)
            .map_err(fail)?;
        // Phase two: none of the unit's groups stage until it is let go.
        // Its own publishes may still run; the halves hold what they cover.
        let (held, quiet) = quiet_slot(parent);
        let holding = std::time::Instant::now();
        if held.released() || held.failed() || held.asleep() {
            drop(held);
            // ALLOC: error path; one message.
            return Err(fail(format!(
                "[{}][{unit}] was let go while it split",
                index.name
            )));
        }
        let term = held.term();
        drop(held);
        // Writes held past the deadline: the split gives way to them.
        let hold = ctx.switch.hold();
        let past_hold = || {
            (holding.elapsed() >= hold).then(|| {
                // ALLOC: error path; one message.
                format!(
                    "[{}][{unit}] held its writes past {} ms before its switch",
                    index.name,
                    hold.as_millis()
                )
            })
        };
        // The unit is still this node's: no other node took it, and wrote
        // to it, before the split was reserved.
        match ctx.holds(index, unit, term) {
            Ok(true) => {}
            Ok(false) => {
                // ALLOC: error path; one message.
                return Err(fail(format!(
                    "[{}][{unit}] is no longer held here at term {term}",
                    index.name
                )));
            }
            Err(e) => return Err(fail(e)),
        }
        if let Some(late) = past_hold() {
            return Err(fail(late));
        }
        let (_, second) = self
            .replay_tail(ctx, log_key, end, built.checkpoint, split, &halves)
            .map_err(fail)?;
        if second > 0 {
            self.publish_halves(publishing, index, split, &halves)
                .map_err(fail)?;
        }
        // Every record the halves were given is in their registers only if
        // they are still held as they were.
        for slot in [&halves.left, &halves.right] {
            let half = lock(slot);
            if half.released() || half.failed() || half.asleep() {
                // ALLOC: error path; one message.
                return Err(fail(format!(
                    "a half of [{}][{unit}] was let go while it split",
                    index.name
                )));
            }
        }
        if let Some(late) = past_hold() {
            return Err(fail(late));
        }
        // The switch: the commit point.
        let switched = swap_layout(&ctx.descriptors, &index.name, &index.uuid, &|layout| {
            // Not pending any more: the unit was opened elsewhere and its
            // writer dropped the split.
            if layout.pending() != Some(&split) {
                return Ok(None);
            }
            layout.apply(split).map(Some).map_err(|e| e.to_string())
        });
        let applied = |layout: &UnitLayout| {
            !layout.units().contains(&split.retired) && layout.units().contains(&split.left)
        };
        let landed = match switched {
            Ok(Swapped::Applied(_)) => true,
            // A retry after a swap whose answer was lost finds it applied.
            Ok(Swapped::Declined(now)) => applied(&now),
            Ok(Swapped::NoLayout) => false,
            // The answer was lost: the layout read once more says.
            Err(_) => ctx
                .read(index)
                .map_or(None, |(now, _, _)| Some(applied(&now)))
                .unwrap_or_else(|| {
                    // Unknown: the unit reopens from the log, and the layout it
                    // reads then decides. The halves hold every record it took.
                    let mut held = lock(parent);
                    held.release();
                    drop(held);
                    self.release(&index.uuid, unit, parent);
                    false
                }),
        };
        if !landed {
            // ALLOC: error path; one message.
            return Err(fail(format!(
                "[{}][{unit}]'s layout did not switch: the split was dropped or the layout changed",
                index.name
            )));
        }
        // The forward first: a group the release turns away finds it.
        self.splits.add(
            &index.uuid,
            split,
            now_millis().saturating_add(ctx.forward_millis),
        );
        let last = self.committer.s3().last_position(log_key);
        let mut held = lock(parent);
        // ALLOC: one id a split.
        held.move_to(ctx.node.clone());
        drop(held);
        self.release(&index.uuid, unit, parent);
        if let Some(opener) = &self.opener {
            // A head not given back is taken by no one: the unit is retired.
            let _ = opener.give_back(&index.name, &index.uuid, unit, term);
        }
        drop(quiet);
        Ok((
            SplitDone {
                split,
                left_docs: built.left.docs,
                right_docs: built.right.docs,
                tail_records: first.saturating_add(second),
            },
            last,
        ))
    }

    fn open_halves(&self, index: &IndexInfo, split: Split) -> Result<Halves, String> {
        let left = self
            .slot_or_open(index, split.left.id)
            .map_err(|e| e.reason)?;
        let right = match self.slot_or_open(index, split.right.id) {
            Ok(right) => right,
            Err(e) => {
                self.let_go(index, split.left.id, &left);
                return Err(e.reason);
            }
        };
        Ok(Halves { left, right })
    }

    /// Replays into the halves the unit's records above `checkpoint` past
    /// `after`: where the read ended, and how many it replayed.
    fn replay_tail(
        &self,
        ctx: &SplitContext,
        log_key: &ShardKey,
        after: Option<Position>,
        checkpoint: i64,
        split: Split,
        halves: &Halves,
    ) -> Result<(Option<Position>, u64), String> {
        let held = self
            .committer
            .s3()
            .held_runs(log_key)
            .map_err(|e| e.to_string())?;
        let own = self.committer.s3().own_reader(&ctx.node);
        let mut replayed = 0u64;
        let end = read_tail(
            &own,
            &held,
            log_key,
            after,
            checkpoint,
            &split,
            |half, record| {
                let slot = match half {
                    Half::Left => &halves.left,
                    Half::Right => &halves.right,
                };
                lock(slot).replay(&record)?;
                replayed = replayed.saturating_add(1);
                Ok(())
            },
        )
        .map_err(|e| e.to_string())?;
        Ok((end.or(after), replayed))
    }

    /// Publishes both halves to their registers: a split's commit is never
    /// only staged, since the log holds its records under the unit.
    fn publish_halves(
        &self,
        publishing: &Publishing,
        index: &IndexInfo,
        split: Split,
        halves: &Halves,
    ) -> Result<(), String> {
        for (unit, slot) in [
            (split.left.id, &halves.left),
            (split.right.id, &halves.right),
        ] {
            // ALLOC: one key a half.
            let key: Key = (index.uuid.clone(), unit);
            self.publish_and_note(publishing, &key, &index.name, slot)?;
        }
        Ok(())
    }

    /// Publishes `slot` to its register, telling the tail and the newest
    /// commit.
    fn publish_and_note(
        &self,
        publishing: &Publishing,
        key: &Key,
        name: &str,
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> Result<(), String> {
        let Some((done, max_seq_no)) = self.publish_shard(publishing, key, name, slot, false)?
        else {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{name}][{}] was let go before it published",
                key.1
            ));
        };
        if let Some(t) = self.tail.get() {
            t.published(&key.0, key.1, max_seq_no);
        }
        self.staged(&key.0, key.1, &done.manifest);
        Ok(())
    }

    /// Lets go of a half: its writes are refused, its head given back.
    fn let_go(&self, index: &IndexInfo, unit: u32, slot: &Arc<Mutex<ShardSlot>>) {
        let mut held = lock(slot);
        held.release();
        let term = held.term();
        drop(held);
        self.release(&index.uuid, unit, slot);
        if let Some(opener) = &self.opener {
            let _ = opener.give_back(&index.name, &index.uuid, unit, term);
        }
    }

    /// Undoes a split that will not switch: the halves are let go (their
    /// blobs are orphans the janitor takes), and the pending split dropped
    /// when it is still this one. Answers `why`.
    pub(super) fn abandon(
        &self,
        ctx: &SplitContext,
        index: &IndexInfo,
        split: Split,
        halves: Option<&Halves>,
        why: &str,
    ) -> String {
        if let Some(halves) = halves {
            self.let_go(index, split.left.id, &halves.left);
            self.let_go(index, split.right.id, &halves.right);
        }
        let dropped = swap_layout(&ctx.descriptors, &index.name, &index.uuid, &|layout| {
            Ok((layout.pending() == Some(&split)).then(|| layout.without_pending()))
        });
        // A pending split left behind is dropped by the unit's next open.
        let left = if dropped.is_err() {
            "; its pending split stays until the unit is opened again"
        } else {
            ""
        };
        // ALLOC: error path; one message.
        format!(
            "the split of [{}][{}] failed: {why}{left}",
            index.name, split.retired.id
        )
    }
}
