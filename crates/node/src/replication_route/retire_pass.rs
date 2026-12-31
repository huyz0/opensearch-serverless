//! One pass of the source's automatic retire (`docs/specs/serverless-clusters`
//! AC-40): the open moves read once, and each move whose copies are due
//! retired page by page, its progress checkpointed in its record.
//!
//! A move is due once its record says `flipped` (or `retiring`), this node's
//! map is at the flip's epoch or later and gives every slot of the span to
//! the target moving nowhere back here, and the hold has passed since both
//! the latest gained time of the span and the flip's own time. The pass then
//! takes the record for this node's run, marks it `retiring`, pages through
//! the catalog's names from the record's cursor (one LIST a page), and
//! retires each index in the span whose seal names this move; every other
//! name in the span is counted and its first names kept as left. Every few
//! pages, or minutes, the cursor and counts are written to the record; at
//! the end the move is marked `retired`, its record keeping what was left.
//! A run that takes the record over meanwhile ends this one at its next
//! write.

use std::time::{Duration, Instant};

use oss_blob::MAX_LIST_KEYS;
use oss_coordinator::indices::admin::BACKING_INDEX_PREFIX;
use oss_mem::Pool;
use oss_meta::{MAX_NAME_BYTES, MetaError, Target};
use oss_rest::RestError;

use super::ReplicationService;
use super::move_record::{self, Entry, Named, Progress, Refusal, Step};
use super::move_record_route::span_stands;
use crate::settings::clusters_live::{Mapped, is_local};

/// Pages between checkpoints.
const CHECKPOINT_PAGES: u32 = 16;
/// The longest between checkpoints.
const CHECKPOINT_EVERY: Duration = Duration::from_secs(120);
/// Who the deletes are published as.
const PRINCIPAL: &str = "_slot_move_retire";
/// What a page of names holds at most.
const PAGE_BYTES: usize = MAX_LIST_KEYS * (MAX_NAME_BYTES + 64);

/// When a move's copies may be retired.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ready {
    /// Not by this pass: not flipped, or the map does not show it yet.
    No,
    /// Once the hold ends at this time.
    At(u64),
    /// Now.
    Now,
}

/// Whether `entry`'s copies may be retired at `now_ms` under `mapped` and
/// a hold of `hold_ms`.
pub(super) fn ready(mapped: &Mapped, entry: &Entry, now_ms: u64, hold_ms: u64) -> Ready {
    if !matches!(entry.step, Step::Flipped | Step::Retiring) || entry.source != mapped.this() {
        return Ready::No;
    }
    let (Some(epoch), Some(flip_ms)) = (entry.flip_epoch, entry.flip_ms) else {
        return Ready::No;
    };
    let (this, target) = (mapped.this(), entry.target.as_str());
    let owned = span_stands(mapped, entry.lo, entry.hi, |at| {
        at.owner == target && at.target != Some(this)
    });
    if mapped.map().epoch() < epoch || !owned {
        return Ready::No;
    }
    let gained = (entry.lo..=entry.hi)
        .filter_map(|slot| mapped.map().place(slot).and_then(|at| at.gained_ms))
        .max()
        .unwrap_or(0);
    let due = gained.max(flip_ms).saturating_add(hold_ms);
    if due <= now_ms {
        Ready::Now
    } else {
        Ready::At(due)
    }
}

/// What became of a name in a retired span.
enum Fate {
    Retired,
    Left,
    Gone,
}

impl ReplicationService {
    /// One pass over the open moves: the earliest time a move's hold ends,
    /// if one waits for it.
    pub(super) fn retire_pass(&self) -> Result<Option<u64>, String> {
        let Some(Ok(mapped)) = self.live.routing() else {
            return Ok(None);
        };
        let (open, _) = self.read_open().map_err(|e| reason(&e))?;
        let hold = self.live.retire_hold_ms();
        let mut next: Option<u64> = None;
        for entry in &open {
            match ready(&mapped, entry, crate::clock::now_millis(), hold) {
                Ready::No => {}
                Ready::At(at) => next = Some(next.map_or(at, |n| n.min(at))),
                Ready::Now => self.retire_move(&mapped, entry)?,
            }
        }
        Ok(next)
    }

    /// The run id this node's passes drive a move by.
    fn retire_run(&self) -> String {
        let mut run = format!("auto-{}", self.ephemeral);
        run.truncate(run.floor_char_boundary(64));
        run
    }

    /// Retires the copies of `entry`'s move, from where its record left off.
    fn retire_move(&self, mapped: &Mapped, entry: &Entry) -> Result<(), String> {
        let (id, run) = (entry.id(), self.retire_run());
        let Some(entry) = self.retire_take(mapped, entry, &id, &run)? else {
            return Ok(());
        };
        let mut progress = entry.retire.clone();
        let reserved = self
            .budget
            .try_reserve(
                Pool::RequestBodies,
                PAGE_BYTES.saturating_add(self.deletes.remove_bytes()),
            )
            .map_err(|e| e.to_string())?;
        let (mut pages, mut saved) = (0u32, Instant::now());
        loop {
            // LIST: one page of the catalog's names, from the record's cursor.
            let (names, next, _) = self
                .descriptors
                .raw_names_after("", progress.cursor.as_deref(), MAX_LIST_KEYS)
                .map_err(|e| e.to_string())?;
            for name in &names {
                if !in_span(mapped, name, (entry.lo, entry.hi)) {
                    continue;
                }
                match self.retire_name(name, &id)? {
                    Fate::Retired => progress.retired = progress.retired.saturating_add(1),
                    Fate::Left => progress.leave(name),
                    Fate::Gone => {}
                }
            }
            progress.cursor = next;
            pages = pages.saturating_add(1);
            if progress.cursor.is_none() {
                break;
            }
            if pages % CHECKPOINT_PAGES == 0 || saved.elapsed() >= CHECKPOINT_EVERY {
                if !self.retire_save(&id, &run, &progress, false)? {
                    return Ok(());
                }
                saved = Instant::now();
            }
        }
        drop(reserved);
        if self.retire_save(&id, &run, &progress, true)? {
            oss_obs::info!(
                "slot move retired",
                id = id.as_str(),
                retired = progress.retired,
                left = progress.left
            );
        }
        Ok(())
    }

    /// Takes `entry`'s move for `run` and marks it `retiring`: the entry as
    /// written, or `None` when it is no longer open past its flip.
    fn retire_take(
        &self,
        mapped: &Mapped,
        entry: &Entry,
        id: &str,
        run: &str,
    ) -> Result<Option<Entry>, String> {
        let named = Named {
            lo: entry.lo,
            hi: entry.hi,
            source: &entry.source,
            target: &entry.target,
            run,
        };
        let epoch = mapped.map().epoch();
        self.change_open(|open| {
            let still = open
                .iter()
                .find(|e| e.id() == id)
                .is_some_and(|e| matches!(e.step, Step::Flipped | Step::Retiring));
            if !still {
                return Ok(None);
            }
            move_record::take(open, &named, epoch, crate::clock::now_millis())
                .and_then(|_| {
                    move_record::step(
                        open,
                        id,
                        run,
                        Step::Retiring,
                        epoch,
                        crate::clock::now_millis(),
                    )
                })
                .map(Some)
                .map_err(|why| super::move_record_route::store_failed(why.reason(id)))
        })
        .map_err(|e| reason(&e))
    }

    /// Writes `progress` to the move's record, and marks it `retired` when
    /// `done`: false when another run took the move, which then drives it.
    fn retire_save(
        &self,
        id: &str,
        run: &str,
        progress: &Progress,
        done: bool,
    ) -> Result<bool, String> {
        let epoch = self
            .live
            .routing()
            .and_then(Result::ok)
            .map_or(0, |m| m.map().epoch());
        let saved = self.change_open(|open| {
            let moved = move_record::checkpoint(open, id, run, progress).and_then(|entry| {
                if done {
                    move_record::step(
                        open,
                        id,
                        run,
                        Step::Retired,
                        epoch,
                        crate::clock::now_millis(),
                    )
                } else {
                    Ok(entry)
                }
            });
            match moved {
                Ok(_) => Ok(true),
                Err(Refusal::Taken(_) | Refusal::NotOpen | Refusal::Order(..)) => Ok(false),
                Err(why) => Err(super::move_record_route::store_failed(why.reason(id))),
            }
        });
        let saved = saved.map_err(|e| reason(&e))?;
        if saved && done {
            // Its record, then out of the open moves.
            self.change_open(|_| Ok(())).map_err(|e| reason(&e))?;
        }
        Ok(saved)
    }

    /// Retires `name` if its seal names move `id`.
    fn retire_name(&self, name: &str, id: &str) -> Result<Fate, String> {
        if name.starts_with(BACKING_INDEX_PREFIX) {
            return Ok(Fate::Left);
        }
        match self.deletes.retire(name, Some(id), PRINCIPAL) {
            Ok(Some(_)) => Ok(Fate::Retired),
            Err(MetaError::Refused { status: 409, .. }) => Ok(Fate::Left),
            Err(e) => Err(e.to_string()),
            // No index: an alias or data stream is left, a name gone is not.
            Ok(None) => {
                // ALLOC: one descriptor buffer, within the reservation.
                let mut buf = vec![0u8; self.deletes.remove_bytes().min(64 << 10)];
                match self.descriptors.resolve(name, &mut buf) {
                    Ok(held) => Ok(match held.target {
                        Target::Absent => Fate::Gone,
                        Target::Index(_) | Target::Alias(_) => Fate::Left,
                    }),
                    // A record past the buffer is there: left.
                    Err(e) if e.is_short_buffer() => Ok(Fate::Left),
                    Err(e) => Err(e.to_string()),
                }
            }
        }
    }
}

/// Whether `name`, not this cluster's own, falls in the slots `lo` to `hi`.
fn in_span(mapped: &Mapped, name: &str, (lo, hi): (u16, u16)) -> bool {
    let slot = oss_format::slot_of(oss_format::tenant_key(name, mapped.map().separator()));
    !is_local(name) && (lo..=hi).contains(&slot)
}

fn reason(e: &RestError) -> String {
    format!("{e:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use oss_format::{ORIGINS_KEY, SELF_KEY, SLOTS_KEY};

    use crate::settings::clusters_live::LiveClusters;

    fn mapped(slots: &str) -> Arc<Mapped> {
        let live = LiveClusters::default();
        let held: &[(&str, &str)] = &[
            (SLOTS_KEY, slots),
            (SELF_KEY, "a"),
            (ORIGINS_KEY, "a=http://h:1,b=http://h:2,c=http://h:3"),
        ];
        live.apply(&held);
        match live.routing() {
            Some(Ok(mapped)) => mapped,
            other => panic!("the map reads: {other:?}"),
        }
    }

    fn flipped(step: Step, flip: Option<(u64, u64)>) -> Entry {
        Entry {
            lo: 100,
            hi: 199,
            source: "a".into(),
            target: "b".into(),
            run: "r1".into(),
            step,
            start_epoch: 1,
            started_ms: 1,
            frozen_ms: Some(2),
            flip_epoch: flip.map(|f| f.0),
            flip_ms: flip.map(|f| f.1),
            ended_ms: None,
            retire: Progress::default(),
        }
    }

    #[test]
    fn a_move_is_ready_past_the_hold_from_its_flip_and_its_latest_gain() {
        let map = mapped("4;_;0-99=a;100-149=b@1000;150-199=b@3000;200-16383=a");
        let entry = flipped(Step::Flipped, Some((4, 2_000)));
        // The later of the gains and the flip, plus the hold.
        assert_eq!(ready(&map, &entry, 0, 500), Ready::At(3_500));
        assert_eq!(ready(&map, &entry, 3_500, 500), Ready::Now);
        let retiring = flipped(Step::Retiring, Some((4, 5_000)));
        assert_eq!(ready(&map, &retiring, 0, 500), Ready::At(5_500));
        // Not flipped, ended, unstamped, another source, or the map behind
        // the flip: not this pass's.
        for step in [Step::Moving, Step::Frozen, Step::CallingOff, Step::Retired] {
            assert_eq!(
                ready(&map, &flipped(step, Some((4, 1))), u64::MAX, 0),
                Ready::No
            );
        }
        assert_eq!(
            ready(&map, &flipped(Step::Flipped, None), u64::MAX, 0),
            Ready::No
        );
        let behind = flipped(Step::Flipped, Some((5, 1)));
        assert_eq!(ready(&map, &behind, u64::MAX, 0), Ready::No);
        let mut theirs = flipped(Step::Flipped, Some((4, 1)));
        theirs.source = "c".into();
        assert_eq!(ready(&map, &theirs, u64::MAX, 0), Ready::No);
    }

    #[test]
    fn a_span_not_all_the_targets_or_moving_back_is_not_ready() {
        let entry = flipped(Step::Flipped, Some((4, 1)));
        for slots in [
            "4;_;0-99=a;100-189=b@1;190-199=a;200-16383=a",
            "4;_;0-99=a;100-199=b>a@1;200-16383=a",
            "4;_;0-99=a;100-199=c@1;200-16383=a",
        ] {
            assert_eq!(
                ready(&mapped(slots), &entry, u64::MAX, 0),
                Ready::No,
                "{slots}"
            );
        }
        // A span the target owns moving on to a third cluster is still
        // retired here.
        let onwards = mapped("4;_;0-99=a;100-199=b>c@1;200-16383=a");
        assert_eq!(ready(&onwards, &entry, u64::MAX, 0), Ready::Now);
    }

    #[test]
    fn only_names_of_the_span_that_are_not_the_clusters_own_are_taken() {
        let map = mapped("4;_;0-16383=a");
        let slot = oss_format::slot_of(oss_format::tenant_key("tenant-42_x", "_"));
        assert!(in_span(&map, "tenant-42_x", (slot, slot)));
        assert!(!in_span(&map, "tenant-42_x", (slot + 1, slot + 1)));
        assert!(!in_span(&map, ".plugins-ml-config", (0, 16_383)));
    }
}
