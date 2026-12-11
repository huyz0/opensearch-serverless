//! What a node's local copies did since start, and its `local` part of
//! the `serverless_copies` stats section (docs/specs/ebs-open-items, O4).

use std::fmt::Write as _;

/// What the copies have done since the node started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Extents held at start, rebuilt from the directory.
    pub rebuilt: u64,
    /// Files deleted at start: of the wrong length, not named as an
    /// extent, or past the bounds.
    pub discarded: u64,
    /// Batches queued.
    pub queued: u64,
    /// Batches dropped because the queue was full.
    pub dropped: u64,
    /// Extents copied.
    pub copied: u64,
    /// Bytes copied.
    pub bytes: u64,
    /// Extents refused because the bounds were full.
    pub refused: u64,
    /// Extents whose copy failed.
    pub failed: u64,
    /// Extents failing a file's own checksum, not counted in `failed`.
    pub corrupt: u64,
    /// Extent files let go and deleted: named by no open shard any more, or
    /// given up to make room.
    pub evicted: u64,
    /// Let-go extent files that could not be deleted; the next start's
    /// rebuild finds them unheld.
    pub delete_failed: u64,
    /// Queued extents skipped because no open shard names them any more.
    pub stale: u64,
    /// Pin logs cut back at start: a crash cut an append short.
    pub torn_pins: u64,
    /// Pin log appends fsynced.
    pub pin_syncs: u64,
    /// Ranged reads the writer's own copies made of the object store, for
    /// files its directory did not hold.
    pub own_from_bucket: u64,
}

impl Stats {
    /// The `local` object: every counter by its field name.
    #[must_use]
    pub fn json(&self) -> String {
        let fields = [
            ("rebuilt", self.rebuilt),
            ("discarded", self.discarded),
            ("queued", self.queued),
            ("dropped", self.dropped),
            ("copied", self.copied),
            ("bytes", self.bytes),
            ("refused", self.refused),
            ("failed", self.failed),
            ("corrupt", self.corrupt),
            ("evicted", self.evicted),
            ("delete_failed", self.delete_failed),
            ("stale", self.stale),
            ("torn_pins", self.torn_pins),
            ("pin_syncs", self.pin_syncs),
            ("own_from_bucket", self.own_from_bucket),
        ];
        // ALLOC: one small object a stats call.
        let mut out = String::with_capacity(320);
        out.push('{');
        for (i, (name, n)) in fields.iter().enumerate() {
            let comma = if i == 0 { "" } else { "," };
            let _ = write!(out, "{comma}\"{name}\":{n}");
        }
        out.push('}');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/ebs-open-items AC-4
    #[test]
    fn every_counter_is_shown_by_its_name() {
        let stats = Stats {
            rebuilt: 1,
            pin_syncs: 14,
            ..Stats::default()
        };
        let json = stats.json();
        assert!(json.starts_with(r#"{"rebuilt":1,"discarded":0,"#), "{json}");
        assert!(
            json.ends_with(r#""pin_syncs":14,"own_from_bucket":0}"#),
            "{json}"
        );
        assert_eq!(json.matches(':').count(), 15);
    }
}
