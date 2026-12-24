//! What an index's storage engine can and must do, resolved from its
//! record in one place ([`EngineCaps`], ADR 0218). An index keeps its
//! segments on node disks when its settings name an
//! `index.serverless.storage.mode` other than `hybrid`, or its record
//! carries the `ebs` format (docs/specs/ebs-accept). Code that reads an
//! index's bytes from the object store by itself (snapshots, exports,
//! followers) refuses such an index rather than miss its segments.
//!
//! Callers ask for the capability they depend on, never for the mode:
//! another engine then changes the answers here and nowhere else.

use crate::cluster_settings::{ClusterSettings, Setting};
use crate::index_record::{EBS_FORMAT, IndexRecord};

/// The setting that names an index's storage mode.
pub const STORAGE_MODE_KEY: &str = "index.serverless.storage.mode";

/// What an index's storage engine can and must do. Each field is one
/// question a caller asks; they agree for the engines built today and
/// diverge for the next one (ADR 0218 section 2).
///
/// Built only by [`EngineCaps::of`], [`EngineCaps::of_settings`] or the
/// named engines, so no caller makes up an engine of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[expect(clippy::struct_excessive_bools, reason = "one flag a question")]
pub struct EngineCaps {
    /// Its segments are in the object store, so a snapshot, a point in
    /// time, a clone, a restore, an export or a follower may read them
    /// from there.
    pub segments_in_bucket: bool,
    /// Its holders keep copies of its files on node disks, confirmed by
    /// the writer and counted towards its health (docs/specs/ebs-accept).
    pub local_copies: bool,
    /// Its copies are its durability: the publish gate always enforces
    /// and its minimum copy count is floored.
    pub copies_are_durability: bool,
    /// Its writes are always acknowledged on the node's quorum write log,
    /// whatever `index.serverless.write_log` says.
    pub quorum_log: bool,
    /// It may join a shared bucket of small indices.
    pub joins_buckets: bool,
}

impl EngineCaps {
    /// The default `hybrid` engine: the object store is the durable tier.
    pub const HYBRID: Self = Self {
        segments_in_bucket: true,
        local_copies: false,
        copies_are_durability: false,
        quorum_log: false,
        joins_buckets: true,
    };

    /// The `ebs` engine: segments on node disks in two zones, writes on
    /// the quorum log.
    pub const EBS: Self = Self {
        segments_in_bucket: false,
        local_copies: true,
        copies_are_durability: true,
        quorum_log: true,
        joins_buckets: false,
    };

    /// The engine of the index `record` describes: its format or its
    /// storage mode setting.
    #[must_use]
    pub fn of(record: &IndexRecord<'_>) -> Self {
        Self::when(on_node_disks(record))
    }

    /// The engine a descriptor's settings name, for a caller that holds
    /// only the settings. A damaged record that names the key reads as
    /// `ebs`, so it fails closed.
    #[must_use]
    pub fn of_settings(settings: &[u8]) -> Self {
        Self::when(off_hybrid(settings))
    }

    const fn when(on_disks: bool) -> Self {
        if on_disks { Self::EBS } else { Self::HYBRID }
    }
}

/// Whether `settings` name a storage mode other than `hybrid`. Settings
/// that do not parse but name the key count, so a damaged record fails
/// closed.
#[must_use]
fn off_hybrid(settings: &[u8]) -> bool {
    match ClusterSettings::parse(settings) {
        Ok(parsed) => match parsed.get(STORAGE_MODE_KEY) {
            None => false,
            Some(Setting::Value(mode)) => mode.trim() != "hybrid",
            Some(Setting::List(_)) => true,
        },
        Err(_) => settings
            .windows(STORAGE_MODE_KEY.len())
            .any(|w| w == STORAGE_MODE_KEY.as_bytes()),
    }
}

/// Whether `record` is an index whose segments are on node disks.
#[must_use]
fn on_node_disks(record: &IndexRecord<'_>) -> bool {
    record.format == EBS_FORMAT || off_hybrid(record.settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/ebs-accept AC-3
    #[test]
    fn the_mode_or_the_format_says_an_index_is_on_node_disks() {
        assert!(!off_hybrid(b"{}"));
        assert!(!off_hybrid(
            br#"{"index.serverless.storage.mode":"hybrid"}"#
        ));
        assert!(off_hybrid(br#"{"index.serverless.storage.mode":"ebs"}"#));
        assert!(off_hybrid(
            br#"{"index":{"serverless":{"storage":{"mode":"ebs"}}}}"#
        ));
        assert!(
            off_hybrid(br#"{"index.serverless.storage.mode":"ebs""#),
            "damaged"
        );
        let plain = IndexRecord::new("a", "u", 1);
        assert!(!on_node_disks(&plain));
        let marked = IndexRecord {
            format: EBS_FORMAT,
            ..IndexRecord::new("a", "u", 1)
        };
        assert!(on_node_disks(&marked), "the format alone");
        let set = IndexRecord {
            settings: br#"{"index.serverless.storage.mode":"ebs"}"#,
            ..IndexRecord::new("a", "u", 1)
        };
        assert!(on_node_disks(&set), "the setting alone");
    }

    #[test]
    fn the_caps_follow_the_record_and_the_settings_alone() {
        assert_eq!(
            EngineCaps::of(&IndexRecord::new("a", "u", 1)),
            EngineCaps::HYBRID
        );
        let marked = IndexRecord {
            format: EBS_FORMAT,
            ..IndexRecord::new("a", "u", 1)
        };
        assert_eq!(EngineCaps::of(&marked), EngineCaps::EBS);
        assert_eq!(EngineCaps::of_settings(b"{}"), EngineCaps::HYBRID);
        assert_eq!(
            EngineCaps::of_settings(br#"{"index.serverless.storage.mode":"ebs""#),
            EngineCaps::EBS,
            "damaged settings fail closed"
        );
        let hybrid = EngineCaps::HYBRID;
        assert!(hybrid.segments_in_bucket && hybrid.joins_buckets);
        assert!(!hybrid.local_copies && !hybrid.copies_are_durability && !hybrid.quorum_log);
        let ebs = EngineCaps::EBS;
        assert!(!ebs.segments_in_bucket && !ebs.joins_buckets);
        assert!(ebs.local_copies && ebs.copies_are_durability && ebs.quorum_log);
    }
}
