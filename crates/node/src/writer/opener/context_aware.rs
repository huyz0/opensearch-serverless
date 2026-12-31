//! Whether the index whose descriptor opens a writer keeps one partition in
//! each segment (`index.context_aware.enabled`).

use oss_writer::mapping::json::{Json, parse};

const KEY: &str = "index.context_aware.enabled";
const MAX_KEY: &str = "index.context_aware.max_partitions";
/// The bound when the setting is not given.
const DEFAULT_MAX: usize = 128;

/// Whether a descriptor's settings turn context-aware segments on.
pub(crate) fn enabled(settings: &[u8]) -> bool {
    of(settings).is_some()
}

/// The partitions a shard may take between refreshes when the descriptor
/// turns the setting on; `None` when it is off, missing or unreadable.
pub(super) fn of(settings: &[u8]) -> Option<usize> {
    let Ok(Json::Obj(members)) = parse(settings) else {
        return None;
    };
    let on = match super::super::publish_age::find(&members, KEY) {
        Some(Json::Bool(v)) => *v,
        Some(Json::Str(v)) => v.trim() == "true",
        _ => false,
    };
    let max = match super::super::publish_age::find(&members, MAX_KEY) {
        Some(Json::Str(v)) => v.trim().parse().ok(),
        Some(Json::Num(v)) => v.trim().parse().ok(),
        _ => None,
    };
    on.then_some(max.filter(|m| *m > 0).unwrap_or(DEFAULT_MAX))
}

#[cfg(test)]
mod tests {
    use super::of;

    #[test]
    fn the_setting_is_read_from_the_descriptor_and_is_off_by_default() {
        assert_eq!(of(br#"{"index.context_aware.enabled":"true"}"#), Some(128));
        assert_eq!(
            of(br#"{"index":{"context_aware":{"enabled":true}}}"#),
            Some(128)
        );
        assert_eq!(of(br#"{"index.context_aware.enabled":"false"}"#), None);
        assert_eq!(of(b"{}"), None);
        assert_eq!(of(b""), None);
    }

    #[test]
    fn the_partition_bound_is_read_from_the_descriptor() {
        let with = |m: &str| {
            of(format!(
                r#"{{"index.context_aware.enabled":"true","index.context_aware.max_partitions":"{m}"}}"#
            )
            .as_bytes())
        };
        assert_eq!(with("3"), Some(3));
        assert_eq!(with("0"), Some(128));
        assert_eq!(with("x"), Some(128));
    }
}
