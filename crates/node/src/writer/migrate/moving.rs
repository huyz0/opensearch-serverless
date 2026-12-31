//! Writes into a slot whose move to another serverless cluster is frozen
//! (`serverless.clusters.slots`, `<owner>><target>!`), or that another
//! cluster owns: a writer answers them `503`, before it opens or wakes the
//! shard, to be sent again once the move ends at its target. The map is
//! this node's own, read in memory; a writer whose map is behind keeps
//! writing until the source's seal stops it.
//!
//! The seal is the proof: the shard's holder publishes every write it
//! acknowledged, then marks the shard's head sealed under the shard's lock,
//! and takes no write after. Every later take of the shard reads the seal
//! from the head and refuses writes as well.

use std::sync::{Arc, OnceLock};

use oss_writer::bulk::IndexInfo;

use crate::settings::clusters_live::LiveClusters;
use crate::writer::OpenRefused;

/// The reason's prefix, which names the refusal's type in a bulk answer.
pub(crate) const FROZEN: &str = "serverless_slot_frozen";

/// The type a write into a sealed shard is refused with.
pub(crate) const SEALED: &str = "serverless_slot_sealed";

/// How many times a seal publishes again when writes landed while it
/// published.
const SEAL_TRIES: u32 = 4;

/// The map a writer reads frozen slots from, once set.
#[derive(Default)]
pub(in crate::writer) struct Frozen {
    live: OnceLock<Arc<LiveClusters>>,
}

impl Frozen {
    /// Why a write into index `name` is refused, or `None` while its slot
    /// is not frozen here. A writer with no map set refuses nothing.
    pub(in crate::writer) fn refusal(&self, name: &str) -> Option<String> {
        let live = self.live.get()?;
        live.frozen_here(name).then(|| {
            // ALLOC: error path; one message.
            format!(
                "{FROZEN}: [{name}] is moving or moved to another serverless cluster; send the \
                 write again once the move ends"
            )
        })
    }
}

/// Why a write into the sealed shard `shard` of `index` is refused.
pub(in crate::writer) fn sealed_reason(index: &IndexInfo, shard: u32) -> String {
    // ALLOC: error path; one message.
    format!(
        "{SEALED}: [{}][{shard}] is sealed for a move to another serverless cluster; send \
         the write again once the move ends",
        index.name
    )
}

impl super::super::WriterRole {
    /// Refuses writes into slots `live`'s map freezes. `false` when a map
    /// was set already.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) fn set_slot_freezes(&self, live: Arc<LiveClusters>) -> bool {
        self.splits.guards.frozen.live.set(live).is_ok()
    }

    /// Seals shard `shard` of `index` for a move, or lifts its seal
    /// (`sealed` false), holding the shard here (taken if it is not:
    /// a take replays and publishes what a dead holder logged). A shard
    /// already sealed asks nothing; a lift always asks the head (or the
    /// member's entry), and clears a member's entry first when the member
    /// opens nowhere. To seal, every write acknowledged is
    /// published, only if any is not; the head is then marked under the
    /// shard's lock, with no group in flight, and the shard takes no write
    /// after. A head swap whose outcome is not known lets the shard go, so
    /// the next write takes it again and reads the head.
    ///
    /// # Errors
    ///
    /// The shard not opening here, a split of it under way, a publish
    /// failing, the head (a member's bucket head) no longer this process's,
    /// writes a bucket seal kept from landing, or writes landing through
    /// every try.
    pub(crate) fn seal_for_move(
        &self,
        index: &IndexInfo,
        shard: u32,
        sealed: bool,
    ) -> Result<(), OpenRefused> {
        let opener = self
            .opener
            .as_ref()
            // ALLOC: error path; one message.
            .ok_or_else(|| OpenRefused::from("this node holds no shard".to_owned()))?;
        let publishing = self
            .publishing
            .as_ref()
            // ALLOC: error path; one message.
            .ok_or_else(|| OpenRefused::from("this node publishes nothing".to_owned()))?;
        if self.splits.get(&index.uuid, shard).is_some()
            || self.splits.is_moving(&index.uuid, shard)
        {
            // ALLOC: error path; one message.
            return Err(format!("[{}][{shard}] is splitting", index.name).into());
        }
        // A refusal names the live holder, for the caller to ask it. A
        // member whose log holds writes its entry's seal keeps out opens
        // nowhere: a lift clears the entry first, then opens it.
        let slot = match self.slot_or_open(index, shard) {
            Err(refused)
                if !sealed
                    && refused.holder.is_none()
                    && opener
                        .lift_entry((&index.name, &index.uuid, shard))
                        .map_err(OpenRefused::from)? =>
            {
                self.slot_or_open(index, shard)?
            }
            opened => opened?,
        };
        // ALLOC: one key a seal.
        let key = (index.uuid.clone(), shard);
        // A lift waits for a publish in flight, which could mark the slot
        // sealed after the lift cleared it. Where the gate is node-wide,
        // publishes wait behind the lift's few head and manifest requests.
        let _gate = (!sealed).then(|| publishing.gate(&key, &index.name));
        for _ in 0..SEAL_TRIES {
            let (mut held, quiet) = super::super::pipelined::quiet_slot(&slot);
            if held.released() || held.failed() {
                // ALLOC: error path; one message.
                return Err(format!("[{}][{shard}] was let go meanwhile", index.name).into());
            }
            // A lift asks the head (or the member's entry) whatever the slot
            // says: a seal can land after the slot opened.
            if sealed && held.sealed() {
                // QUIESCED: `quiet_slot` above holds the shard's groups back.
                if publishing.unpublished(&key, held.max_seq_no()) {
                    // A bucket's seal landed after this process opened the
                    // member and took writes: they cannot land while sealed.
                    // ALLOC: error path; one message.
                    return Err(format!(
                        "[{}][{shard}] took writes the seal keeps from landing: lift the seal \
                         and seal again",
                        index.name
                    )
                    .into());
                }
                return Ok(());
            }
            // QUIESCED: `quiet_slot` above holds the shard's groups back.
            if sealed && publishing.unpublished(&key, held.max_seq_no()) {
                drop((held, quiet));
                self.publish_shard(publishing, &key, &index.name, &slot, false)
                    .map_err(OpenRefused::from)?;
                continue;
            }
            let at = (index.name.as_str(), index.uuid.as_str(), shard);
            return match opener.seal(at, held.term(), sealed) {
                Ok(oss_cluster::heads::Sealing::Done) => {
                    held.set_sealed(sealed);
                    Ok(())
                }
                Ok(oss_cluster::heads::Sealing::Bucketed { .. }) => Err(format!(
                    "[{}][{shard}] is a bucket's member and buckets are off here",
                    index.name
                )
                .into()),
                outcome => {
                    // The head may say sealed, or another process holds it:
                    // this slot takes nothing more on its own word.
                    held.release();
                    self.release(&index.uuid, shard, &slot);
                    Err(OpenRefused::from(match outcome {
                        Err(e) => e,
                        // ALLOC: error path; one message.
                        Ok(_) => format!(
                            "[{}][{shard}]'s head no longer names this node at term {}",
                            index.name,
                            held.term()
                        ),
                    }))
                }
            };
        }
        // ALLOC: error path; one message.
        Err(format!(
            "[{}][{shard}] took writes through {SEAL_TRIES} publishes; freeze its slot first",
            index.name
        )
        .into())
    }
}
