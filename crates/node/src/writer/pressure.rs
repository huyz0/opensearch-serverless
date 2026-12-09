//! The publish pass's last step: shards whose kept tail nears its bound
//! have their register written before the keep must drop records.

use crate::tail_keep::Pressed;

use super::refresh::Wrote;
use super::{Publishing, WriterRole};

impl WriterRole {
    /// With commit staging and the pressure switch on, writes the register
    /// of every shard the tail reports pressed, `flush_threads` at once: its
    /// staged commit when that holds what the keep must let go of (as the
    /// age checkpoint does, whatever its age), else a full publish. The
    /// failures, one message a shard.
    pub(super) fn relieve_pressed(&self, publishing: &Publishing) -> Vec<String> {
        if !publishing
            .checkpoint_age()
            .is_some_and(|age| age.pressure_flush())
        {
            return Vec::new();
        }
        let Some(tail) = self.tail.get() else {
            return Vec::new();
        };
        let pressed = tail.pressed();
        super::bounded::run_bounded(&pressed, publishing.flush_threads(), |p| {
            self.relieve_one(publishing, p).err()
        })
        .into_iter()
        .flatten()
        // ALLOC: error path; one message a failed shard.
        .collect()
    }

    /// [`Self::relieve_pressed`] for one shard: how its register was
    /// written, or its failure. The tail counts each write that landed.
    fn relieve_one(&self, publishing: &Publishing, pressed: &Pressed) -> Result<Wrote, String> {
        let Some(tail) = self.tail.get() else {
            return Ok(Wrote::Nothing);
        };
        // ALLOC: one key a pressed shard, once a pass.
        let key = (pressed.uuid.clone(), pressed.shard);
        let wrote = if publishing
            .staged_through(&key)
            .is_some_and(|through| through >= pressed.through)
        {
            self.checkpoint_one(publishing, &key, true)?
        } else {
            // A refresh may have published the shard since the keep was read:
            // a full publish then would cost an upload for nothing.
            if !tail.holds_through(&key.0, key.1, pressed.through) {
                return Ok(Wrote::Nothing);
            }
            // Not written here, or going: nothing to publish.
            let (Some(index), Some(slot)) = (self.names.name_of(&key.0), self.slot(&key.0, key.1))
            else {
                return Ok(Wrote::Nothing);
            };
            // Copies short or backing off: the publish would be refused after
            // quiescing the shard and taking a snapshot, every pass.
            if !publishing.copies_ready(&key, &index) {
                // ALLOC: error path; one message a short shard.
                return Err(format!(
                    "[{}][{}] {}",
                    key.0,
                    key.1,
                    oss_writer::publish::PublishError::CopiesShort
                ));
            }
            self.publish_in_full(publishing, &key, &index, &slot)?
        };
        match wrote {
            Wrote::Flushed => tail.relieved(true),
            Wrote::Published => tail.relieved(false),
            Wrote::Nothing => {}
        }
        Ok(wrote)
    }
}
