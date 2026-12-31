//! Merges the caller runs without holding the shard: after a refresh, the
//! caller takes the merge a full tier wants while it holds the shard
//! ([`Shard::take_merge`]), runs it with the shard let go
//! ([`ShardMerge::run`]), and publishes it holding the shard again
//! ([`Shard::publish_merge`]). Writes, refreshes and flushes go on
//! meanwhile; the next refresh commits what the publish replaced.

use lucene_index::index_writer::{FailedMerge, MergeAbort, RanMerge, TakenMerge};
use lucene_store::Directory;

use super::merge::{Admission, MergeGuard, native_peak};
use super::{Shard, message};

/// A merge taken from a shard, with the gate's guard it holds until it is
/// published or discarded.
#[must_use = "a taken merge is published or discarded, or the shard merges nothing more"]
pub struct ShardMerge {
    taken: TakenMerge,
    guard: Box<dyn MergeGuard>,
}

/// A merge that ran, or failed: publish it with [`Shard::publish_merge`].
#[must_use = "a merge that ran is published or discarded, or the shard merges nothing more"]
pub struct RanShardMerge {
    ran: Result<RanMerge, Box<FailedMerge>>,
    _guard: Box<dyn MergeGuard>,
}

impl ShardMerge {
    /// A handle that stops the run at its next write.
    pub fn abort_handle(&self) -> MergeAbort {
        self.taken.abort_handle()
    }

    /// The segments the merge reads.
    pub fn sources(&self) -> &[String] {
        self.taken.sources()
    }

    /// Writes the merged segment into `dir`, the shard's directory, under the
    /// node's write reserve as a merge in place is, then fsyncs its files,
    /// so the commit that names them, holding the shard, has little left
    /// to sync.
    pub fn run(self, dir: &dyn Directory) -> RanShardMerge {
        // ALLOC: one segment name per merge run.
        let merged = self.taken.merged_segment().to_owned();
        let ran = oss_doc::substring_reserve::writing(|| self.taken.run(dir));
        if ran.is_ok() {
            sync_segment(dir, &merged);
        }
        RanShardMerge {
            ran,
            _guard: self.guard,
        }
    }
}

impl RanShardMerge {
    /// Whether the run failed.
    pub fn failed(&self) -> bool {
        self.ran.is_err()
    }

    /// Deletes what the run wrote, for a merge its shard can no longer
    /// publish: the shard closed, or cancelled the merge
    /// ([`Shard::cancel_merge`]). Call it before another writer opens the
    /// directory, which may reuse the merged segment's name.
    pub fn discard(self, dir: &dyn Directory) {
        match self.ran {
            Ok(ran) => ran.discard(dir),
            Err(failed) => failed.discard(dir),
        }
    }
}

impl Shard<'_> {
    /// Whether a refresh committed since the last take, so a merge may be
    /// due, for a shard whose caller takes its merges.
    pub fn merge_due(&self) -> bool {
        self.merging.as_ref().is_some_and(|m| m.taken && m.due) && !self.writer.merge_in_flight()
    }

    /// The merge a full tier wants, when the node's gate allows it: the
    /// caller runs it without the shard and hands it to
    /// [`Self::publish_merge`]. `None` when none is due, the gate refuses,
    /// or one is in flight.
    ///
    /// # Errors
    ///
    /// The writer refusing the take (segment sizes it cannot read).
    pub fn take_merge(&mut self) -> Result<Option<ShardMerge>, String> {
        if let Some(merging) = &mut self.merging {
            merging.due = false;
            merging.refused = false;
        }
        if self.writer.merge_in_flight() {
            return Ok(None);
        }
        let Some((config, admission)) = self.merge_admission()? else {
            return Ok(None);
        };
        let taken = match admission {
            Admission::Ordinary(guard) => self
                .writer
                .take_merge(&config)
                .map(|taken| taken.map(|taken| ShardMerge { taken, guard })),
            Admission::Native(native) => {
                let Some(gate) = self.merge_gate().cloned() else {
                    return Ok(None);
                };
                let mut refused = false;
                let taken = self
                    .writer
                    .take_merge_with_admission(&config, |bytes, max_docs| {
                        let guard = gate.try_start(native_peak(native, bytes, max_docs));
                        refused = guard.is_none();
                        guard
                    })
                    .map(|taken| taken.map(|(taken, guard)| ShardMerge { taken, guard }));
                if refused {
                    self.note_refused();
                }
                taken
            }
        };
        taken.map_err(|e| {
            self.merge_failures = self.merge_failures.saturating_add(1);
            message(&e)
        })
    }

    /// Makes a merge the gate refused due again, for a caller that retries
    /// on a schedule of its own rather than at each use of the shard.
    pub fn retry_refused_merge(&mut self) {
        if let Some(merging) = &mut self.merging {
            merging.due |= std::mem::take(&mut merging.refused);
        }
    }

    /// Puts the merged segment in place of its sources; the next refresh
    /// commits it, and the next merge is due at once. A failed run is abandoned and its files deleted. Returns
    /// whether a merged segment was published: `false` for a failed run, or
    /// for a merge whose source left the index while it ran.
    ///
    /// # Errors
    ///
    /// The writer refusing the publish: the merge was cancelled, or the
    /// publish failed. Either way its files are deleted and the sources
    /// stay; the shard is otherwise as before.
    pub fn publish_merge(&mut self, ran: RanShardMerge) -> Result<bool, String> {
        let published = match ran.ran {
            Ok(ran) => self.writer.publish_merge(ran).map_err(|e| message(&e)),
            Err(failed) => {
                let error = self.writer.abandon_merge(failed);
                if matches!(error, lucene_index::index_writer::Error::MergeAborted) {
                    Ok(false)
                } else {
                    Err(message(&error))
                }
            }
        };
        match published {
            Err(_) => self.merge_failures = self.merge_failures.saturating_add(1),
            // The tier may want another merge now, as the writer's own
            // scheduler would start the next one, rather than at the next
            // refresh.
            Ok(_) => {
                if let Some(merging) = &mut self.merging {
                    merging.due = true;
                }
            }
        }
        published
    }

    /// Gives up the merge in flight: aborts its run and releases its
    /// sources. Its result is then only discarded.
    pub fn cancel_merge(&mut self) {
        self.writer.cancel_merge();
    }
}

/// Fsyncs the files of `segment` in `dir`. Best effort: the commit that
/// names them syncs whatever this did not.
fn sync_segment(dir: &dyn Directory, segment: &str) {
    let Ok(names) = dir.list_all() else {
        return;
    };
    let files: Vec<String> = names
        .into_iter()
        .filter(|name| {
            name.strip_prefix(segment)
                .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('_'))
        })
        // ALLOC: the segment's file names, a handful per merge.
        .collect();
    if !files.is_empty() {
        let _ = dir.sync(&files);
    }
}
