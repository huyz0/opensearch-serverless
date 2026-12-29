//! The write block a follow holds (`docs/specs/replication` AC-11): while
//! the follow's record is active, an update that lifts its follower's
//! `index.blocks.write` is refused, since a write there would be lost at
//! the follow's next step. Only such an update pays for it: one GET of the
//! record.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_rest::RestError;

use super::{Setting, SettingsService};
use crate::route_util::refuse;
use crate::writer::migrate::follow;

/// The follow records an update reads: the store and the cluster's base.
pub(super) type Follows = Option<(Arc<dyn BlobStore>, String)>;

/// Whether `requested` lifts the write block: sets it to anything but
/// `true`, or removes it.
fn lifts_write_block(requested: &[Setting]) -> bool {
    requested
        .iter()
        .any(|(key, value)| key == "index.blocks.write" && value.as_deref() != Some("true"))
}

impl SettingsService {
    /// Has an update refuse to lift the write block of an index a follow
    /// under `base` of `store` holds.
    #[must_use]
    pub fn with_follows(mut self, store: Arc<dyn BlobStore>, base: &str) -> Self {
        // ALLOC: the base, once a node.
        self.follows = Some((store, base.to_owned()));
        self
    }

    /// Refuses `requested` when it lifts the write block of `index`
    /// (incarnation `uuid`) while a follow into it is active.
    pub(super) fn refuse_lifting_a_follow(
        &self,
        index: &str,
        uuid: &str,
        requested: &[Setting],
    ) -> Result<(), RestError> {
        let Some((store, base)) = &self.follows else {
            return Ok(());
        };
        if !lifts_write_block(requested) {
            return Ok(());
        }
        let held =
            follow::read(&**store, base, index).map_err(|e| refuse(503, "unavailable", e))?;
        match held {
            Some((record, _)) if record.state.is_active() && record.follower_uuid == uuid => {
                Err(refuse(
                    400,
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "[{index}] follows [{}] of remote [{}]: stop the replication before lifting index.blocks.write",
                        record.leader_index, record.leader_alias
                    ),
                ))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::lifts_write_block;

    fn set(value: Option<&str>) -> Vec<(String, Option<String>)> {
        vec![("index.blocks.write".to_owned(), value.map(str::to_owned))]
    }

    #[test]
    fn lifting_is_any_value_but_true_or_a_removal() {
        assert!(!lifts_write_block(&set(Some("true"))));
        assert!(lifts_write_block(&set(Some("false"))));
        assert!(lifts_write_block(&set(None)));
        assert!(!lifts_write_block(&[(
            "index.blocks.read".to_owned(),
            Some("false".to_owned())
        )]));
    }
}
