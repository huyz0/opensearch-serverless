//! Whether an index keeps its segments on node disks: its settings name an
//! `index.serverless.storage.mode` other than `hybrid`, or its record
//! carries the `ebs` format (docs/specs/ebs-accept). Code that reads an
//! index's bytes from the object store by itself (snapshots, exports,
//! followers) refuses such an index rather than miss its segments.

use crate::cluster_settings::{ClusterSettings, Setting};
use crate::index_record::{EBS_FORMAT, IndexRecord};

/// The setting that names an index's storage mode.
pub const STORAGE_MODE_KEY: &str = "index.serverless.storage.mode";

/// Whether `settings` name a storage mode other than `hybrid`. Settings
/// that do not parse but name the key count, so a damaged record fails
/// closed.
#[must_use]
pub fn off_hybrid(settings: &[u8]) -> bool {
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
pub fn on_node_disks(record: &IndexRecord<'_>) -> bool {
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
}
