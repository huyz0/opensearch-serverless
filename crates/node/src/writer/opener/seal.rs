//! The opener's half of a slot move's seal: the head swap, by the process
//! that holds the shard.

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
        self.heads
            .seal(
                (index, shard),
                (&self.node_id, &self.ephemeral_id),
                term,
                uuid,
                sealed,
            )
            .map_err(|e| e.to_string())
    }
}
