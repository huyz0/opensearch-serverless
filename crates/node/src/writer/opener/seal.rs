//! The opener's half of a slot move's seal: the head swap, by the process
//! that holds the shard, or for a bucket's member the swap of its entry in
//! the bucket's manifest, then a read of the bucket's head to make sure no
//! take read the manifest before it.

use oss_cluster::heads::Sealing;

use super::HeadOpener;

impl HeadOpener {
    /// [`super::ShardOpener::seal`] over this opener's heads.
    pub(super) fn seal_head(
        &self,
        (index, uuid, shard): (&str, &str, u32),
        term: i64,
        sealed: bool,
    ) -> Result<Sealing, String> {
        let owner = (self.node_id.as_str(), self.ephemeral_id.as_str());
        let outcome = self
            .heads
            .seal((index, shard), owner, term, uuid, sealed)
            .map_err(|e| e.to_string())?;
        let Sealing::Bucketed { bucket } = &outcome else {
            return Ok(outcome);
        };
        let Some(members) = &self.member_commit else {
            return Ok(outcome);
        };
        members.seal(bucket, uuid, sealed)?;
        // A take of the bucket between the head read and the manifest swap
        // may have read the manifest unsealed: the head says whether one did.
        let holds = self
            .heads
            .holds((index, shard), owner, term, uuid)
            .map_err(|e| e.to_string())?;
        Ok(if holds {
            Sealing::Done
        } else {
            Sealing::NotOwned
        })
    }

    /// [`super::ShardOpener::lift_entry`] over this opener's heads: one
    /// descriptor read to find the member's bucket, then a fresh read of the
    /// manifest and, when sealed, one swap. A lift lets writes in, so it
    /// needs no head: the swap is conditional on the manifest's version.
    pub(super) fn lift_member(
        &self,
        (index, uuid, shard): (&str, &str, u32),
    ) -> Result<bool, String> {
        let Some(members) = &self.member_commit else {
            return Ok(false);
        };
        let Some(bucket) = self
            .heads
            .bucket_of((index, shard), uuid)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        let (_, sealed) = members.read(&bucket, uuid)?;
        if sealed {
            members.seal(&bucket, uuid, false)?;
        }
        Ok(sealed)
    }
}
