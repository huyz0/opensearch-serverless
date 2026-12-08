//! Tombstone retention for the index whose descriptor opens a writer.

use oss_writer::index::GC_DELETES_MILLIS;
use oss_writer::mapping::json::{Json, parse};

const KEY: &str = "index.gc_deletes";

/// `None` means immediate expiry. Missing or unreadable settings use the
/// stock default, including descriptors written before this setting applied.
pub(super) fn of(settings: &[u8]) -> Option<u64> {
    let Ok(Json::Obj(members)) = parse(settings) else {
        return Some(GC_DELETES_MILLIS);
    };
    match super::publish_age::find(&members, KEY) {
        Some(Json::Str(value) | Json::Num(value)) if value.trim() == "-1" => None,
        Some(Json::Str(value) | Json::Num(value)) => {
            Some(crate::time_value::time_millis(KEY, value.trim()).unwrap_or(GC_DELETES_MILLIS))
        }
        _ => Some(GC_DELETES_MILLIS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_delete_retention_reads_duration_and_immediate_expiry() {
        assert_eq!(of(br#"{"index":{"gc_deletes":"5s"}}"#), Some(5000));
        assert_eq!(of(br#"{"index.gc_deletes":0}"#), Some(0));
        assert_eq!(of(br#"{"index.gc_deletes":"-1"}"#), None);
        assert_eq!(of(b"{}"), Some(GC_DELETES_MILLIS));
        assert_eq!(
            of(br#"{"index.gc_deletes":"bad"}"#),
            Some(GC_DELETES_MILLIS)
        );
        assert_eq!(of(b""), Some(GC_DELETES_MILLIS));
    }
}
