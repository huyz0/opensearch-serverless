//! Where an existing primary goes: to a node whose copy is in sync, the
//! healthiest and freshest first, if the deciders let it (or force it).
//!
//! Ported from `PrimaryShardAllocator.java` at 3.10.0 (`isResponsibleFor`,
//! `getInEligibleShardDecision`, `getAllocationDecision`,
//! `buildNodeShardsResult`, `buildNodesToAllocate`, the candidate
//! comparators) without explanations.

use std::cmp::Ordering;

use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_wire::gateway::{GatewayStartedShard, ReplicationCheckpoint};
use oss_transport::exception::ExceptionKind;

use super::fetch::Answer;
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::deciders::Deciders;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::metadata_update::in_sync;

/// `ShardLockObtainFailedException`'s registry id: a locked store still
/// counts as a valid copy.
const SHARD_LOCK_OBTAIN_FAILED: i32 = 147;

/// What the primary allocator decided for one copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Decided {
    /// `NOT_TAKEN`: the balancer places it.
    NotTaken,
    /// `yes`: on this node, under this allocation id.
    Yes { node: String, allocation_id: String },
    /// `no` or `throttle`: ignored with this `AllocationStatus`.
    Ignore(u8),
}

/// `isResponsibleFor`: an unassigned primary recovering from its store or
/// a snapshot.
pub(super) fn responsible(copy: &Copy) -> bool {
    copy.primary()
        && copy.unassigned()
        && matches!(
            copy.routing.recovery_source,
            Some(RecoverySource::ExistingStore { .. } | RecoverySource::Snapshot(_))
        )
}

/// One node's started-shard answer for the copy (`NodeGatewayStartedShard`).
struct Candidate<'d> {
    node: &'d str,
    state: &'d GatewayStartedShard,
}

/// `getAllocationDecision` with the fetched data: `None` while fetching.
pub(super) fn decide(
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
    data: Option<&[(String, super::fetch::NodeEntry)]>,
    pending: bool,
) -> Result<Decided, AllocationError> {
    use crate::unassigned::status;
    let Some(data) = data else {
        return Ok(Decided::Ignore(status::FETCHING_SHARD_DATA));
    };
    let metadata = round.index(&copy.shard)?;
    let in_sync = in_sync(metadata, copy.shard.id);
    let snapshot = matches!(
        copy.routing.recovery_source,
        Some(RecoverySource::Snapshot(_))
    );
    // ALLOC: one entry per node that answered.
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    for (node, entry) in data {
        let Some(Answer::Started(state)) = entry.answers.get(&copy.shard) else {
            continue;
        };
        if round.ignores(&copy.shard, node) {
            continue;
        }
        let usable = match &state.store_exception {
            None => true,
            Some(e) => {
                e.exception.kind == Some(ExceptionKind::OpenSearch(SHARD_LOCK_OBTAIN_FAILED))
            }
        };
        let Some(id) = state.allocation_id.as_deref().filter(|_| usable) else {
            continue;
        };
        if snapshot || in_sync.iter().any(|s| s == id) {
            candidates.push(Candidate { node, state });
        }
    }
    candidates.sort_by(|a, b| compare(a.state, b.state, snapshot, &in_sync));
    if candidates.is_empty() {
        return Ok(if snapshot {
            Decided::NotTaken
        } else {
            Decided::Ignore(status::NO_VALID_SHARD_COPY)
        });
    }
    let (mut yes, throttled, no) = sort_by_decision(&candidates, copy, round, deciders, false)?;
    let mut throttle = false;
    if yes.is_none() {
        if throttled == 0 && no > 0 {
            let (forced, forced_throttled, _) =
                sort_by_decision(&candidates, copy, round, deciders, true)?;
            yes = forced;
            throttle = yes.is_none() && forced_throttled > 0;
        } else {
            throttle = true;
        }
    }
    if pending {
        return Ok(Decided::Ignore(status::FETCHING_SHARD_DATA));
    }
    Ok(match yes {
        Some(c) => Decided::Yes {
            node: c.node.to_owned(),
            allocation_id: c.state.allocation_id.clone().unwrap_or_default(),
        },
        None if throttle => Decided::Ignore(status::DECIDERS_THROTTLED),
        None => Decided::Ignore(status::DECIDERS_NO),
    })
}

/// `buildNodesToAllocate`: the first candidate the deciders say yes to,
/// and how many said throttle and no.
fn sort_by_decision<'c, 'd>(
    candidates: &'c [Candidate<'d>],
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
    force: bool,
) -> Result<(Option<&'c Candidate<'d>>, usize, usize), AllocationError> {
    let mut yes = None;
    let (mut throttled, mut no) = (0usize, 0usize);
    for c in candidates {
        let Some(node) = round.routing_nodes().node(c.node) else {
            continue;
        };
        let decision = if force {
            deciders.can_force_allocate_primary(copy, node, round)?
        } else {
            deciders.can_allocate_on(copy, node, round)?
        };
        match decision.kind() {
            Kind::Throttle => throttled = throttled.saturating_add(1),
            Kind::No => no = no.saturating_add(1),
            Kind::Yes => {
                if yes.is_none() {
                    yes = Some(c);
                }
            }
        }
    }
    Ok((yes, throttled, no))
}

/// `createActiveShardComparator`: in-sync first when any copy will do (a
/// snapshot), then no store failure, then a former primary, then the
/// most advanced checkpoint (a missing one last).
fn compare(
    a: &GatewayStartedShard,
    b: &GatewayStartedShard,
    snapshot: bool,
    in_sync: &[String],
) -> Ordering {
    let in_sync_of = |s: &GatewayStartedShard| {
        s.allocation_id
            .as_ref()
            .is_some_and(|id| in_sync.iter().any(|x| x == id))
    };
    let matching = if snapshot {
        in_sync_of(b).cmp(&in_sync_of(a))
    } else {
        Ordering::Equal
    };
    matching
        .then_with(|| {
            b.store_exception
                .is_none()
                .cmp(&a.store_exception.is_none())
        })
        .then_with(|| b.primary.cmp(&a.primary))
        .then_with(|| checkpoint_cmp(a.checkpoint.as_ref(), b.checkpoint.as_ref()))
}

/// `Comparator.nullsLast(naturalOrder())` over `ReplicationCheckpoint`,
/// whose order puts the one ahead first.
fn checkpoint_cmp(
    a: Option<&ReplicationCheckpoint>,
    b: Option<&ReplicationCheckpoint>,
) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let ahead = |x: &ReplicationCheckpoint, y: &ReplicationCheckpoint| {
                x.primary_term > y.primary_term
                    || (x.primary_term == y.primary_term
                        && x.segment_infos_version > y.segment_infos_version)
            };
            if ahead(a, b) {
                Ordering::Less
            } else if ahead(b, a) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use oss_stock_wire::shard::{Index, ShardId};

    use super::*;

    fn at(term: i64, version: i64) -> ReplicationCheckpoint {
        ReplicationCheckpoint {
            shard: ShardId {
                index: Index {
                    name: "i".into(),
                    uuid: "u".into(),
                },
                id: 0,
            },
            primary_term: term,
            segments_gen: 1,
            segment_infos_version: version,
            length: 0,
            codec: "Lucene104".into(),
            metadata: Vec::new(),
            created_timestamp: 0,
        }
    }

    fn copy(id: &str, checkpoint: Option<ReplicationCheckpoint>) -> GatewayStartedShard {
        GatewayStartedShard {
            allocation_id: Some(id.into()),
            primary: false,
            store_exception: None,
            checkpoint,
        }
    }

    #[test]
    fn checkpoints_ahead_first_and_none_last() {
        let (a, b) = (at(2, 5), at(2, 9));
        assert_eq!(checkpoint_cmp(Some(&b), Some(&a)), Ordering::Less);
        assert_eq!(checkpoint_cmp(Some(&a), Some(&b)), Ordering::Greater);
        assert_eq!(checkpoint_cmp(Some(&at(3, 0)), Some(&b)), Ordering::Less);
        assert_eq!(checkpoint_cmp(Some(&a), Some(&a.clone())), Ordering::Equal);
        assert_eq!(checkpoint_cmp(None, Some(&a)), Ordering::Greater);
        assert_eq!(checkpoint_cmp(Some(&a), None), Ordering::Less);
        assert_eq!(checkpoint_cmp(None, None), Ordering::Equal);
    }

    #[test]
    fn a_snapshot_restore_puts_in_sync_copies_first() {
        let in_sync = vec!["kept".to_owned()];
        let (kept, other) = (copy("kept", None), copy("other", Some(at(9, 9))));
        assert_eq!(compare(&kept, &other, true, &in_sync), Ordering::Less);
        // Outside a restore only the checkpoint tells them apart.
        assert_eq!(compare(&kept, &other, false, &in_sync), Ordering::Greater);
    }
}
