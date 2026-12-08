//! Whether the index whose descriptor opens a writer keeps one partition in
//! each segment (`index.context_aware.enabled`).

use oss_writer::mapping::json::{Json, parse};

const KEY: &str = "index.context_aware.enabled";

/// The setting a descriptor holds; off when missing or unreadable.
pub(super) fn of(settings: &[u8]) -> bool {
    let Ok(Json::Obj(members)) = parse(settings) else {
        return false;
    };
    match super::super::publish_age::find(&members, KEY) {
        Some(Json::Bool(v)) => *v,
        Some(Json::Str(v)) => v.trim() == "true",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::of;

    #[test]
    fn the_setting_is_read_from_the_descriptor_and_is_off_by_default() {
        assert!(of(br#"{"index.context_aware.enabled":"true"}"#));
        assert!(of(br#"{"index":{"context_aware":{"enabled":true}}}"#));
        assert!(!of(br#"{"index.context_aware.enabled":"false"}"#));
        assert!(!of(b"{}"));
        assert!(!of(b""));
    }
}
