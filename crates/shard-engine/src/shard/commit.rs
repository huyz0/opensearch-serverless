//! A shard's refresh and the files of its last commit.

use super::{CommitPoint, Shard, message};

/// `SequenceNumbers.MAX_SEQ_NO`: the commit user data key of the highest
/// sequence number a commit holds.
pub const MAX_SEQ_NO_KEY: &str = "max_seq_no";

/// `SequenceNumbers.LOCAL_CHECKPOINT_KEY`.
pub const LOCAL_CHECKPOINT_KEY: &str = "local_checkpoint";

/// `Translog.TRANSLOG_UUID_KEY`: the translog a commit belongs to, which
/// `InternalEngine`'s constructor requires of the commit it opens.
pub const TRANSLOG_UUID_KEY: &str = "translog_uuid";

/// `Engine.HISTORY_UUID_KEY`.
pub const HISTORY_UUID_KEY: &str = "history_uuid";

/// `Engine.MAX_UNSAFE_AUTO_ID_TIMESTAMP_COMMIT_ID`: the highest auto-generated
/// id timestamp a commit's shard took; `IndexShard` asserts a commit has it.
pub const MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY: &str = "max_unsafe_auto_id_timestamp";

/// `Engine.MIN_RETAINED_SEQNO`: the lowest sequence number soft deletes
/// keep, which peer recovery reads from a commit.
pub const MIN_RETAINED_SEQ_NO_KEY: &str = "min_retained_seq_no";

impl Shard<'_> {
    /// Commits what the writer holds and looks up versions in the new
    /// segments, keeping only deletes in the version map.
    ///
    /// With a [`CommitPoint`] set ([`Shard::set_commit_point`]), the commit
    /// takes its user data: the caller keeps the checkpoints and the
    /// translog. Without one, a primary's writes complete in order, so the
    /// local checkpoint is the highest sequence number given.
    ///
    /// # Errors
    ///
    /// The commit or the new reader failing.
    pub fn refresh(&mut self) -> Result<(), String> {
        let point = self.commit_point.take();
        let done = self.refresh_with(point.as_ref());
        self.commit_point = point;
        done
    }

    fn refresh_with(&mut self, point: Option<&CommitPoint>) -> Result<(), String> {
        self.flush_native().map_err(|e| message(&e))?;
        self.partitions.clear();
        let given: &[&str] = if point.is_some() {
            &[
                MAX_SEQ_NO_KEY,
                LOCAL_CHECKPOINT_KEY,
                TRANSLOG_UUID_KEY,
                HISTORY_UUID_KEY,
                MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY,
                MIN_RETAINED_SEQ_NO_KEY,
            ]
        } else {
            &[MAX_SEQ_NO_KEY, LOCAL_CHECKPOINT_KEY]
        };
        let mut data: Vec<(String, String)> = self
            .writer
            .live_commit_data()
            .iter()
            .filter(|(k, _)| !given.contains(&k.as_str()))
            // ALLOC: the commit's user data, a few entries, once a refresh.
            .cloned()
            .collect();
        if let Some(p) = point {
            let timestamp = p.max_unsafe_auto_id_timestamp;
            let retained = p.min_retained_seq_no;
            // ALLOC: four entries of commit user data a refresh.
            let given = [
                (TRANSLOG_UUID_KEY, p.translog_uuid.clone()),
                (HISTORY_UUID_KEY, p.history_uuid.clone()),
                // ALLOC: two numbers' text.
                (MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY, timestamp.to_string()),
                (MIN_RETAINED_SEQ_NO_KEY, retained.to_string()),
            ];
            // ALLOC: the four keys' text a refresh.
            data.extend(given.map(|(k, v)| (k.to_owned(), v)));
        }
        let (local, max) = match point {
            Some(p) => (p.local_checkpoint, p.max_seq_no),
            None => (self.max_seq_no, self.max_seq_no),
        };
        // A shard made from nothing carries the ids `Store.createEmpty` gives,
        // so a Java writer taking it over finds the translog UUID its engine
        // requires; a commit that has them keeps them.
        for key in [TRANSLOG_UUID_KEY, HISTORY_UUID_KEY] {
            if !data.iter().any(|(k, _)| k == key) {
                let id = crate::ids::new_id().map_err(|e| message(&e))?;
                // ALLOC: a key's text, twice on a shard's first commit.
                data.push((key.to_owned(), id));
            }
        }
        // This node takes no auto-generated ids, so a commit with none says -1,
        // as `Store.createEmpty` does; a Java engine's own value is kept.
        if !data
            .iter()
            .any(|(k, _)| k == MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY)
        {
            // ALLOC: a key's text and "-1", once on a shard's first commit.
            data.push((MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY.to_owned(), "-1".to_owned()));
        }
        // ALLOC: two entries of commit user data a refresh.
        // ALLOC: two numbers' text a refresh.
        data.push((LOCAL_CHECKPOINT_KEY.to_owned(), local.to_string()));
        data.push((MAX_SEQ_NO_KEY.to_owned(), max.to_string()));
        // Nothing written since the last commit and its data the same: a
        // commit would only write a new `segments_N` naming the same
        // segments, which a publish would then upload. Setting commit data
        // counts as a change, so it is set only when there is one.
        if self.writer.has_uncommitted_changes()
            || !same_entries(self.writer.live_commit_data(), &data)
        {
            self.writer.set_live_commit_data(data);
            oss_doc::substring_reserve::writing(|| self.writer.commit())
                .map_err(|e| message(&e))?;
        }
        // Merging after the commit, under the node's guard, then a second
        // commit that names what the merge made.
        // A merge that fails is skipped: the commit above is durable, and
        // the next refresh's commit names whatever the writer holds then.
        match self.merge_small_segments() {
            Ok(true) => {
                if oss_doc::substring_reserve::writing(|| self.writer.commit()).is_err() {
                    self.merge_failures = self.merge_failures.saturating_add(1);
                }
            }
            Ok(false) => {}
            Err(_) => self.merge_failures = self.merge_failures.saturating_add(1),
        }
        self.open_reader()?;
        self.versions.refreshed();
        // Retain sequence identity long enough for replay's duplicate check,
        // even when version-conflict checks expire the delete earlier.
        let replay_retention = self
            .gc_deletes_millis
            .unwrap_or_default()
            .max(super::GC_DELETES_MILLIS);
        self.versions
            .prune_deletes((self.clock)(), replay_retention);
        Ok(())
    }

    /// The generation of the writer's last commit: a refresh that wrote no
    /// commit leaves it as it was.
    #[must_use]
    pub fn commit_generation(&self) -> i64 {
        self.writer.segment_infos().generation
    }

    /// How many merges, or commits that named a merge, failed and were skipped.
    #[must_use]
    pub fn merge_failures(&self) -> u64 {
        self.merge_failures
    }

    /// The files of the last commit, `segments_N` included: what a publish
    /// of the commit `refresh` made uploads.
    ///
    /// # Errors
    ///
    /// A segment's files not listing.
    pub fn committed_files(&self) -> Result<Vec<String>, String> {
        lucene_index::index_file_deleter::files_of_infos(
            self.dir,
            self.writer.segment_infos(),
            true,
        )
        .map_err(|e| message(&e))
    }
}

/// Whether two sets of commit user data hold the same entries, in any order.
fn same_entries(a: &[(String, String)], b: &[(String, String)]) -> bool {
    a.len() == b.len() && b.iter().all(|e| a.contains(e))
}
