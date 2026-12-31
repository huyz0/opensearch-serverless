//! The write block a follow holds (`docs/specs/replication` AC-11): until
//! the follow's record is stopped, an update that lifts its follower's
//! `index.blocks.write` is refused, since a write there would be lost at
//! the follow's next step. A follower still marked with its leader
//! (AC-15) is refused from its descriptor alone; an unmarked one pays one
//! GET of the record.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_rest::RestError;

use super::{Setting, SettingsService};
use crate::route_util::refuse;
use crate::writer::migrate::follow::{self, State};

/// The follow records an update reads: the store and the cluster's base.
pub(super) type Follows = Option<(Arc<dyn BlobStore>, String)>;

/// Whether `requested` lifts the write block: sets it to anything but
/// `true`, or removes it.
fn lifts_write_block(requested: &[Setting]) -> bool {
    requested
        .iter()
        .any(|(key, value)| key == "index.blocks.write" && value.as_deref() != Some("true"))
}

/// Whether the stored settings name a follower's leader.
fn carries_mark(stored: &[u8]) -> bool {
    oss_format::ClusterSettings::parse(stored).is_ok_and(|parsed| {
        parsed
            .get(oss_writer::bulk::FOLLOWER_KEY)
            .is_some_and(|leader| !matches!(leader, oss_format::Setting::Value(v) if v.is_empty()))
    })
}

/// Whether `record` holds the block of the index incarnation `uuid`: until
/// it is stopped, since a failed follow's heads are raised by `_stop`.
fn holds_block(record: &follow::Follow, uuid: &str) -> bool {
    record.state != State::Stopped && record.follower_uuid == uuid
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
    /// (incarnation `uuid`) while a follow into it is not stopped.
    pub(super) fn refuse_lifting_a_follow(
        &self,
        index: &str,
        (uuid, stored): (&str, &[u8]),
        requested: &[Setting],
    ) -> Result<(), RestError> {
        if !lifts_write_block(requested) {
            return Ok(());
        }
        // Only a stop lifts the block of a marked follower, with its mark in
        // the same swap: a stop cut short after its record was written
        // stopped has not raised the heads yet. Read from the descriptor in
        // hand, so it costs no request.
        if carries_mark(stored) {
            return Err(refuse(
                400,
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{index}] is a follower: stop the replication, whose _stop lifts index.blocks.write"
                ),
            ));
        }
        let Some((store, base)) = &self.follows else {
            return Ok(());
        };
        let held =
            follow::read(&**store, base, index).map_err(|e| refuse(503, "unavailable", e))?;
        match held {
            Some((record, _)) if holds_block(&record, uuid) => {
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
    #[test]
    fn a_mark_naming_a_leader_is_carried() {
        assert!(carries_mark(
            br#"{"index.blocks.write":"true","index.plugins.replication.follower.leader_index":"east:one"}"#
        ));
        assert!(!carries_mark(
            br#"{"index.plugins.replication.follower.leader_index":""}"#
        ));
        assert!(!carries_mark(br#"{"index.blocks.write":"true"}"#));
    }

    use super::{carries_mark, holds_block, lifts_write_block};
    use crate::writer::migrate::follow::{Follow, State};

    #[test]
    fn every_follow_but_a_stopped_one_holds_its_own_followers_block() {
        let mut record = Follow {
            follower: "copy".into(),
            follower_uuid: "u1".into(),
            leader_alias: "east".into(),
            leader_index: "logs".into(),
            leader_uuid: "l1".into(),
            leader_bucket: None,
            shards: 1,
            state: State::Bootstrapping,
            reason: None,
            reason_kind: None,
            epoch: 0,
            started_millis: 1,
            node: None,
            ephemeral: None,
            claimed_millis: None,
        };
        for (state, holds) in [
            (State::Bootstrapping, true),
            (State::Syncing, true),
            (State::Failed, true),
            (State::Paused, true),
            (State::Stopped, false),
        ] {
            record.state = state;
            assert_eq!(holds_block(&record, "u1"), holds, "{state:?}");
            assert!(!holds_block(&record, "u2"), "another incarnation");
        }
    }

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
