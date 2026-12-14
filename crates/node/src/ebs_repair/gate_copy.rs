//! [`ShardCopy`] over the node's own repair gates and the shared drain
//! step (docs/specs/ebs-repair-walk, W2): look, keep, look again, with the
//! object store counted as the writer's one copy in hybrid mode.

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::copies::WriterCopy;

use super::walk::{Copied, NO_COPY, ShardCopy};
use crate::copy_gate::CopyGates;
use crate::ebs_drain::{DrainCommits, Shard, Step, Waiting, keep_up};

/// Copies shards up through `gates`, reading indices through `commits`.
pub struct GateCopy {
    /// The repair's own gates: never the publisher's, and they never send
    /// a release.
    pub gates: Arc<CopyGates>,
    /// The shards' indices.
    pub commits: Arc<DrainCommits>,
    /// The longest one commit's asks may take.
    pub budget: Duration,
}

impl ShardCopy for GateCopy {
    fn index_facts(&self, index: &str) -> Result<(Option<u64>, bool), String> {
        self.commits.index_facts(index)
    }

    fn walk_started(&self) {
        self.commits.forget();
    }

    fn copy_up(&self, index: &str, shard: &str) -> Result<Copied, &'static str> {
        let (uuid, number) = shard
            .rsplit_once('/')
            .and_then(|(uuid, n)| Some((uuid, n.parse::<u32>().ok()?)))
            .filter(|(uuid, _)| !uuid.is_empty())
            .ok_or("error")?;
        let gate = self.gates.for_shard(index, uuid, number);
        let at = Shard {
            index,
            uuid,
            number,
            gate: &gate,
            // Hybrid: the object store keeps every commit, one copy in a
            // zone of its own; a look of an index on node disks counts
            // none (keep_on_disks).
            writer: WriterCopy::Regional,
            budget: self.budget,
            // The coordinator of a repair may hold nothing of the shard.
            holds: false,
        };
        match keep_up(
            &*self.commits,
            &at,
            &|key, files| vec![(key, Arc::clone(files))],
            &|| false,
        ) {
            Ok(Step::Settled) => Ok(Copied::Kept),
            Ok(Step::Gone) => Ok(Copied::Gone),
            // Every holder asked had no source with the files.
            Err(Waiting::Fleet) if gate.found_none() => Err(NO_COPY),
            Err(reason) => Err(reason.as_str()),
        }
    }
}
