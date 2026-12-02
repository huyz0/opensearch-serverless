//! The manifest's `topics` key: the change-hint topics the host registers
//! for a plugin at load (docs/specs/plugin-change-hint).

use crate::descriptor::{DescriptorError, Members};
use crate::json::Value;
use crate::manifest::{ManifestPoint, array, serves};
use crate::meta_topics::valid_name;

/// The most topics one plugin may name.
pub const MAX_TOPICS: usize = 8;

/// The topics a manifest names, in order: each a plain name, none repeated,
/// and only with the `lifecycle` point and the `meta.changed` event that
/// deliver a peer's change.
pub(crate) fn topics(
    top: &Members,
    points: &[ManifestPoint],
    events: &[String],
) -> Result<Vec<String>, DescriptorError> {
    let Some(items) = array(top, "topics")? else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_TOPICS {
        return Err(DescriptorError::at("topics", "more than 8 topics"));
    }
    if !serves(points, "lifecycle") || !events.iter().any(|e| e == crate::meta_topics::EVENT_KIND) {
        return Err(DescriptorError::at(
            "topics",
            "needs the lifecycle point and the meta.changed event",
        ));
    }
    // ALLOC: one manifest, at most MAX_TOPICS names of at most 48 bytes.
    let mut out: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item {
            Value::Str(s) if valid_name(s) && !out.contains(s) => out.push(s.clone()),
            _ => {
                return Err(DescriptorError::at(
                    &format!("topics[{i}]"),
                    "not a plain topic name, or repeated",
                ));
            }
        }
    }
    Ok(out)
}
