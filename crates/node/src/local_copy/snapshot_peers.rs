//! The source a snapshot take of a shard on node disks reads its blobs'
//! files from (docs/specs/ebs-snapshots): the nodes its commit names, over
//! the holders' copy lane, through the same named-peer source a holder's
//! ask uses. Nothing is read from the object store.

use std::time::{Duration, Instant};

use oss_blob::BlobResult;
use oss_blob::copy::RangeSource;
use oss_meta::PeerRanges;

use super::Holders;
use super::peer_hold::NamedPeers;
use crate::local_copy::LocalCopies;

/// The longest one blob of a take waits on the nodes it reads from.
pub const SNAPSHOT_PEER_DEADLINE: Duration = Duration::from_secs(600);

impl PeerRanges for LocalCopies {
    fn with_nodes(
        &self,
        nodes: &[String],
        read: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool> {
        self.holders.with_nodes(nodes, read)
    }
}

impl Holders {
    /// [`PeerRanges::with_nodes`] over the dial the node installed; false
    /// before one is, or when it reaches none of `nodes`.
    fn with_nodes(
        &self,
        nodes: &[String],
        read: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool> {
        let Some(dial) = self.dial.get() else {
            return Ok(false);
        };
        let until = Instant::now().checked_add(SNAPSHOT_PEER_DEADLINE);
        let peers = NamedPeers::new(nodes, dial, (&self.peer_hold, until));
        if peers.is_empty() {
            return Ok(false);
        }
        read(&peers).map(|()| true)
    }
}
