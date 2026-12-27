//! A dead node's write log: deleted once nothing in it is unpublished.
//!
//! Ported from the shell's `ShardSettlement.collectNodeLog`.

mod inherited;
mod own;
mod quorum;
mod seams;

pub use inherited::settled_by_proof;
pub use own::OwnJudged;
pub use seams::{Commits, Committed, FencedLog, FencedQuorumLog, NodeLogs, QuorumLogs};

use oss_cluster::Membership;
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::routing::UnitLayout;
use oss_format::{ShardHead, ShardKey};
use oss_meta::DescriptorStore;

use crate::JanitorError;

/// What collecting one node's log did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collected {
    /// The node has no lease, names no epochs, or is live.
    Nothing,
    /// Something in the log is not yet published, or the lease moved.
    StillNeeded,
    /// A dry run found the log collectable and left it.
    WouldCollect,
    /// The lease forgot the epochs and the log was deleted.
    Collected,
}

/// Collects dead nodes' write logs.
pub struct Collector<'a> {
    membership: &'a Membership,
    heads: &'a ShardHeadStore,
    descriptors: &'a DescriptorStore,
    logs: &'a dyn NodeLogs,
    commits: &'a dyn Commits,
    clock: &'a dyn Fn() -> i64,
    dry_run: bool,
    quorum: Option<&'a dyn QuorumLogs>,
}

impl<'a> Collector<'a> {
    /// A collector over the deployment's leases, heads and descriptors,
    /// reading logs and commits through the seams, judging liveness by
    /// `clock`.
    pub fn new(
        membership: &'a Membership,
        heads: &'a ShardHeadStore,
        descriptors: &'a DescriptorStore,
        logs: &'a dyn NodeLogs,
        commits: &'a dyn Commits,
        clock: &'a dyn Fn() -> i64,
        dry_run: bool,
    ) -> Self {
        Self {
            membership,
            heads,
            descriptors,
            logs,
            commits,
            clock,
            dry_run,
            quorum: None,
        }
    }

    /// This collector, also collecting the quorum logs of dead nodes whose
    /// lease says they may hold some, read through `quorum`.
    #[must_use]
    pub fn with_quorum(mut self, quorum: &'a dyn QuorumLogs) -> Self {
        self.quorum = Some(quorum);
        self
    }

    /// Collects `node`'s logs if it is dead and they are fully published:
    /// its S3 write log, then its quorum log when its lease says it may
    /// hold one and this collector reads quorum logs.
    ///
    /// # Errors
    ///
    /// [`JanitorError`] for a failed read, fence or swap, or a delete that
    /// failed after the lease let the epochs go.
    pub fn collect(&self, node: &str, buf: &mut [u8]) -> Result<Collected, JanitorError> {
        let Some(lease) = self.membership.read(node)? else {
            return Ok(Collected::Nothing);
        };
        let now = (self.clock)();
        // Back from an outage the others get a lifetime to renew first.
        let live =
            !lease.revoked && !lease.is_expired_at(now) || self.membership.in_outage_grace(now);
        if live {
            return Ok(Collected::Nothing);
        }
        let s3 = if lease.node_log.is_empty() {
            Collected::Nothing
        } else {
            self.collect_s3(node, lease.node_log.clone(), buf)?
        };
        if matches!(s3, Collected::StillNeeded | Collected::WouldCollect) {
            return Ok(s3);
        }
        let quorum = match self.quorum {
            Some(logs) if lease.quorum_log => {
                self.collect_quorum(logs, node, &lease.ephemeral_id, buf)?
            }
            _ => Collected::Nothing,
        };
        Ok(match (s3, quorum) {
            (_, Collected::Nothing) => s3,
            (_, quorum) => quorum,
        })
    }

    fn collect_s3(
        &self,
        node: &str,
        epochs: Vec<oss_format::NodeLogEpoch>,
        buf: &mut [u8],
    ) -> Result<Collected, JanitorError> {
        // Every epoch is fenced first, so a node that is not as dead as it
        // looks adds nothing after what is read.
        let log = self.logs.fence(node, &epochs)?;
        for shard in log.named()? {
            if !self.published_past(node, &shard, log.as_ref(), buf)? {
                return Ok(Collected::StillNeeded);
            }
        }
        if self.dry_run {
            return Ok(Collected::WouldCollect);
        }
        let ends = log.ends()?;
        // What to delete, settled before the lease forgets the epochs: a
        // lease that no longer names them leaves nothing to retry from.
        // ALLOC: one range an epoch the lease names, at most MAX_LEASE_BYTES' worth.
        let mut ranges = Vec::with_capacity(epochs.len());
        for epoch in &epochs {
            let out_of_range = || JanitorError::Log("an epoch number out of range".into());
            let number = u64::try_from(epoch.epoch).map_err(|_| out_of_range())?;
            let from = u64::try_from(epoch.trim).map_err(|_| out_of_range())?;
            let landed = u64::try_from(epoch.landed).map_err(|_| out_of_range())?;
            // From the trim point the lease recorded (the node deleted below
            // it itself, up to a renewal's worth) through the fence's end, or
            // the landed hint where the fence names none.
            let end = ends.get(&number).copied().unwrap_or(landed);
            ranges.push((number, from, end.saturating_add(1)));
        }
        // The lease stops naming the epochs by a swap a returning node wins;
        // only then do the blobs go.
        if !self.membership.forget_node_log(node, &epochs)? {
            return Ok(Collected::StillNeeded);
        }
        for (number, from, to) in ranges {
            self.logs.delete_range(node, number, from, to)?;
        }
        Ok(Collected::Collected)
    }

    /// Whether `shard`'s published commit holds everything `log` holds of it.
    fn published_past(
        &self,
        node: &str,
        shard: &ShardKey,
        log: &dyn FencedLog,
        buf: &mut [u8],
    ) -> Result<bool, JanitorError> {
        let held_by = |head: &ShardHead| head.owner_node_id.as_deref() == Some(node);
        Ok(self.standing(shard, log, buf, &held_by)? == Standing::Published)
    }

    /// How `shard` stands against what `log` holds of it, a head `held_by`
    /// says is the writer's whose log it is being settled or taken first.
    fn standing(
        &self,
        shard: &ShardKey,
        log: &dyn FencedLog,
        buf: &mut [u8],
        held_by: &dyn Fn(&ShardHead) -> bool,
    ) -> Result<Standing, JanitorError> {
        let Some(name) = shard.index_name.as_deref() else {
            return Ok(Standing::Needed);
        };
        let Some(bucket) = self.live_bucket(name, shard, buf)? else {
            return Ok(Standing::Published);
        };
        // A head still the log writer's own: settled or taken first, and
        // judged then.
        if self
            .heads
            .read(name, shard.shard)?
            .is_some_and(|head| held_by(&head))
        {
            return Ok(Standing::HeadHeld);
        }
        self.by_commit(name, shard, bucket.as_deref(), log)
    }

    /// As [`Self::standing`], but a shard whose commit already holds what
    /// `log` holds of it is published whoever holds its head: only a shard
    /// still needed is to be taken first.
    fn standing_commit_first(
        &self,
        shard: &ShardKey,
        log: &dyn FencedLog,
        buf: &mut [u8],
        held_by: &dyn Fn(&ShardHead) -> bool,
    ) -> Result<Standing, JanitorError> {
        let Some(name) = shard.index_name.as_deref() else {
            return Ok(Standing::Needed);
        };
        let Some(bucket) = self.live_bucket(name, shard, buf)? else {
            return Ok(Standing::Published);
        };
        let standing = self.by_commit(name, shard, bucket.as_deref(), log)?;
        if standing == Standing::Needed
            && self
                .heads
                .read(name, shard.shard)?
                .is_some_and(|head| held_by(&head))
        {
            return Ok(Standing::HeadHeld);
        }
        Ok(standing)
    }

    /// The bucket of `shard`'s index incarnation, or `None` when nothing of
    /// it is read again: deleted, recreated under the name, or a unit a
    /// split retired (the switch landed only once its halves published
    /// every record it acknowledged).
    fn live_bucket(
        &self,
        name: &str,
        shard: &ShardKey,
        buf: &mut [u8],
    ) -> Result<Option<Option<String>>, JanitorError> {
        Ok(match self.descriptors.get(name, buf)? {
            None => None,
            Some(record) if *record.uuid != *shard.index_uuid => None,
            Some(record) if retired(record.unit_layout, shard.shard) => None,
            // ALLOC: one id, once a shard judged.
            Some(record) => Some(record.bucket.as_deref().map(str::to_owned)),
        })
    }

    /// Whether `shard`'s published commit holds everything `log` holds of it.
    fn by_commit(
        &self,
        name: &str,
        shard: &ShardKey,
        bucket: Option<&str>,
        log: &dyn FencedLog,
    ) -> Result<Standing, JanitorError> {
        let held = log.max_seq_no_of(shard)?;
        if held < 0 {
            return Ok(Standing::Published);
        }
        let published =
            match self
                .commits
                .committed(name, &shard.index_uuid, bucket, shard.shard)?
            {
                Committed::Absent | Committed::Commit(None) => false,
                Committed::Commit(Some(checkpoint)) => checkpoint >= held,
            };
        Ok(if published {
            Standing::Published
        } else {
            Standing::Needed
        })
    }
}

/// How a shard a log names stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Its published commit holds everything the log holds of it.
    Published,
    /// Not yet.
    Needed,
    /// Its head is still the log writer's: taken first, judged then.
    HeadHeld,
}

/// Whether `unit` is neither a live unit of the layout in `bytes` nor a
/// half its pending split reserved: a unit a split retired. An index
/// without a layout, or one that does not read, retires nothing.
fn retired(bytes: Option<&[u8]>, unit: u32) -> bool {
    let Some(layout) = bytes.and_then(|b| UnitLayout::parse(b).ok()) else {
        return false;
    };
    let live = layout.units().iter().any(|u| u.id == unit)
        || layout
            .pending()
            .is_some_and(|p| p.left.id == unit || p.right.id == unit);
    !live
}

#[cfg(test)]
mod tests {
    use oss_cluster::routing::{ShardMode, UnitLayout};

    use super::retired;

    fn bytes(layout: &UnitLayout) -> Vec<u8> {
        let mut out = vec![0u8; 4096];
        let n = layout.to_record().write(&mut out).expect("write");
        out.truncate(n);
        out
    }

    #[test]
    fn only_a_unit_neither_live_nor_a_pending_half_is_retired() {
        let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
        let split = whole.plan_split(0).expect("plan");
        let applied = bytes(&whole.apply(split).expect("applied"));
        let pending = bytes(&whole.with_pending(split).expect("pending"));
        assert!(retired(Some(&applied), 0));
        assert!(!retired(Some(&applied), split.left.id));
        assert!(!retired(Some(&pending), 0));
        assert!(!retired(Some(&pending), split.right.id));
        assert!(!retired(None, 0), "no layout");
        assert!(!retired(Some(b"not a layout"), 0), "unreadable");
    }
}
