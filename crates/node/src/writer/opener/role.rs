//! The writer role's side of opening: asking the opener for a shard a
//! write names and this node does not hold.

use std::sync::{Arc, Mutex};

use oss_writer::bulk::IndexInfo;

use super::{OpenRefused, ShardOpener};
use crate::writer::{ShardSlot, WriterRole, lock};

impl WriterRole {
    /// Asks `opener` to open a shard a write names and this node does not
    /// hold.
    #[must_use]
    pub fn with_opener(mut self, opener: Arc<dyn ShardOpener>) -> Self {
        self.opener = Some(opener);
        self
    }

    /// Hands the shards this role opens `models`, the node's resident k-NN
    /// models; only the first call counts.
    pub fn set_models(&self, models: Arc<dyn oss_doc::lucene::ModelLookup>) {
        let _ = self.models.set(models);
    }

    /// The held shard, opened first through the opener when it is not held.
    pub(in crate::writer) fn slot_or_open(
        &self,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<Arc<Mutex<ShardSlot>>, OpenRefused> {
        if let Some(slot) = self.slot(&index.uuid, shard) {
            return Ok(slot);
        }
        let not_open = || {
            OpenRefused::from(format!(
                // ALLOC: error path; one message.
                "cannot index into [{}][{shard}]: not open on this node",
                index.name
            ))
        };
        // A follow lands commits on a follower's shards; a writer's publish
        // at a landed step's term would drop them (docs/specs/replication).
        if index.write_block == oss_writer::bulk::WriteBlock::Following {
            return Err(OpenRefused::from(following(&index.name)));
        }
        let opener = self.opener.as_ref().ok_or_else(not_open)?;
        let _opening = lock(self.opening.stripe(&index.uuid, shard));
        // Another group may have opened it while this one waited.
        if let Some(slot) = self.slot(&index.uuid, shard) {
            return Ok(slot);
        }
        // With a cap, opens go one at a time: the cap is read, then spent.
        let _admitting = self
            .cap
            .get()
            .filter(|c| c.max > 0)
            .map(|_| lock(&self.opening.admitting));
        self.admit_open(index, shard)?;
        // A shard woken and put to sleep again before it is looked up is
        // woken again; a threshold near zero is the only way to see it.
        // A take whose claim found the register past the commit it restored
        // (a deposed writer's late swap) opens again from the register.
        let mut moved = None;
        for _ in 0..3 {
            match opener.open(self, index, shard) {
                Ok(()) => {}
                Err(e) if e.reason.contains(oss_writer::publish::CLAIM_MOVED) => {
                    moved = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            }
            if let Some(slot) = self.slot(&index.uuid, shard) {
                return Ok(slot);
            }
        }
        Err(moved.unwrap_or_else(not_open))
    }
}

/// Why no writer opens a shard of `index`, a follower while its follow runs.
pub(in crate::writer) fn following(index: &str) -> String {
    // ALLOC: error path; one message.
    format!(
        "[{index}] follows a leader index: its shards open no writer until the follow is stopped"
    )
}

/// Whether stored index settings mark a follower while its follow runs:
/// the leader named beside `index.blocks.write`, as the routes read them.
pub(in crate::writer) fn following_settings(settings: &[u8]) -> bool {
    let Ok(parsed) = oss_format::ClusterSettings::parse(settings) else {
        return false;
    };
    let value = |key: &str| match parsed.get(key) {
        Some(oss_format::Setting::Value(v)) => v.as_str(),
        _ => "",
    };
    !value(oss_writer::bulk::FOLLOWER_KEY).is_empty() && value("index.blocks.write") == "true"
}

impl WriterRole {
    /// Holds `shard` of `index`, opening it through the opener when it is
    /// not held: the take a write would make, made without one.
    ///
    /// # Errors
    ///
    /// Why the shard cannot be held here.
    pub fn hold(&self, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused> {
        self.slot_or_open(index, shard).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::following_settings;

    #[test]
    fn a_follower_is_marked_beside_its_block_flat_or_as_a_bool() {
        let key = oss_writer::bulk::FOLLOWER_KEY;
        assert!(following_settings(
            format!(r#"{{"index.blocks.write":"true","{key}":"east:one"}}"#).as_bytes()
        ));
        assert!(following_settings(
            format!(r#"{{"index.blocks.write":true,"{key}":"east:one"}}"#).as_bytes()
        ));
        assert!(!following_settings(
            format!(r#"{{"{key}":"east:one"}}"#).as_bytes()
        ));
        assert!(!following_settings(br#"{"index.blocks.write":"true"}"#));
    }
}
