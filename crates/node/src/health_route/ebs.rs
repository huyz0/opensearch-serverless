//! What live leases say of indices on node disks, as health reads them
//! (docs/specs/ebs-health): no request. An index a lease names as lost is
//! red; one named as waiting, or whose shard owner's quorum epoch is
//! degraded, is yellow. Without an index the cluster is red when any
//! lease names a lost shard and yellow when any waits or is degraded.

use oss_coordinator::cluster::health::Status;
use oss_format::{EbsNamed, NodeLease};

use super::HealthSource;

/// What one index asked about is, as far as leases say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexEbs {
    /// The index keeps its data on node disks.
    pub on_disks: bool,
    /// Its status from the leases.
    pub status: Status,
}

/// The `ebs` parts of the live leases.
#[derive(Default)]
pub(super) struct EbsLeases {
    /// The lost parts.
    lost: Vec<EbsNamed>,
    /// The waiting parts.
    waiting: Vec<EbsNamed>,
    /// Nodes whose quorum epoch is degraded: id and process.
    degraded: Vec<(String, String)>,
    /// The most indices one lease says it keeps copies of.
    held_most: u32,
}

impl EbsLeases {
    /// Reads `live` (unexpired, unrevoked leases).
    pub(super) fn of<'a>(live: impl Iterator<Item = &'a NodeLease>) -> Self {
        let mut out = Self::default();
        for lease in live {
            let ebs = &lease.ebs;
            if let Some(lost) = ebs.lost.as_ref().filter(|n| n.count > 0) {
                // ALLOC: one entry a lease naming lost shards, a few at most.
                out.lost.push(lost.clone());
            }
            if let Some(waiting) = ebs.waiting.as_ref().filter(|n| n.count > 0) {
                // ALLOC: one entry a lease naming waiting shards.
                out.waiting.push(waiting.clone());
            }
            if ebs.degraded {
                // ALLOC: one entry a degraded writer.
                out.degraded
                    .push((lease.node_id.clone(), lease.ephemeral_id.clone()));
            }
            if let Some(held) = ebs.held.as_ref() {
                out.held_most = out.held_most.max(held.count);
            }
        }
        out
    }

    /// The cluster's status, with no index asked about.
    pub(super) fn cluster(&self) -> Status {
        if !self.lost.is_empty() {
            Status::Red
        } else if !self.waiting.is_empty() || !self.degraded.is_empty() {
            Status::Yellow
        } else {
            Status::Green
        }
    }

    /// Whether the node and process that own a shard say their quorum
    /// epoch is degraded (a head naming no process matches the node).
    pub(super) fn degraded_owner(&self, node: &str, ephemeral: Option<&str>) -> bool {
        self.degraded
            .iter()
            .any(|(n, e)| n == node && ephemeral.is_none_or(|x| x == e))
    }

    /// Index `uuid`'s status: red when a lease names it lost, or names lost
    /// shards with no uuids while it is on node disks; yellow when one
    /// names it waiting the same way, or `owner_degraded`.
    pub(super) fn index(&self, uuid: &str, on_disks: bool, owner_degraded: bool) -> Status {
        let hits = |parts: &[EbsNamed]| {
            on_disks && parts.iter().any(|n| n.names(uuid) || n.uuids.is_empty())
        };
        if hits(&self.lost) {
            Status::Red
        } else if hits(&self.waiting) || (on_disks && owner_degraded) {
            Status::Yellow
        } else {
            Status::Green
        }
    }

    /// The most indices on node disks one live node keeps copies of: a
    /// lower bound of how many exist; 0 when none says.
    pub(super) fn at_least(&self) -> u32 {
        self.held_most
    }
}

/// The live leases' `ebs` parts, from the membership `source` holds (no
/// request); none when it cannot be read.
pub(super) fn leases(source: &dyn HealthSource) -> EbsLeases {
    let mut out = EbsLeases::default();
    source.visit_members(&mut |live| out = EbsLeases::of(live.iter()));
    out
}

/// Writes `,"ebs_indices_present":true,"ebs_indices_at_least":n` when a
/// live node keeps copies of indices on node disks; nothing otherwise, so
/// a cluster without them answers as before.
pub(super) fn presence(out: &mut Vec<u8>, at_least: u32) -> std::io::Result<()> {
    use std::io::Write;
    if at_least == 0 {
        return Ok(());
    }
    write!(
        out,
        ",\"ebs_indices_present\":true,\"ebs_indices_at_least\":{at_least}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(node: &str, set: impl FnOnce(&mut oss_format::EbsHealth)) -> NodeLease {
        let mut lease = NodeLease::new(node, "e", "a", i64::MAX);
        set(&mut lease.ebs);
        lease
    }

    fn named(count: u32, uuids: &[&str]) -> Option<EbsNamed> {
        Some(EbsNamed {
            count,
            uuids: uuids.iter().map(|u| (*u).to_owned()).collect(),
        })
    }

    // docs/specs/ebs-health AC-2, AC-3, AC-4
    #[test]
    fn lost_is_red_waiting_or_degraded_yellow_and_held_a_lower_bound() {
        let none = EbsLeases::of([lease("n0", |_| {})].iter());
        assert_eq!(none.cluster(), Status::Green);
        assert_eq!(none.at_least(), 0);
        let leases = [
            lease("n1", |e| e.lost = named(1, &["lost-u"])),
            lease("n2", |e| {
                e.waiting = named(2, &["wait-u"]);
                e.held = named(3, &[]);
            }),
            lease("n3", |e| {
                e.degraded = true;
                e.held = named(5, &[]);
            }),
        ];
        let all = EbsLeases::of(leases.iter());
        assert_eq!(all.cluster(), Status::Red);
        assert_eq!(all.at_least(), 5);
        assert_eq!(all.index("lost-u", true, false), Status::Red);
        assert_eq!(all.index("wait-u", true, false), Status::Yellow);
        assert_eq!(all.index("other", true, false), Status::Green);
        assert_eq!(all.index("other", true, true), Status::Yellow);
        assert_eq!(all.index("lost-u", false, true), Status::Green, "hybrid");
        assert!(all.degraded_owner("n3", Some("e")) && all.degraded_owner("n3", None));
        assert!(!all.degraded_owner("n3", Some("old")) && !all.degraded_owner("n1", None));
        let quiet = EbsLeases::of(leases[1..].iter());
        assert_eq!(quiet.cluster(), Status::Yellow);
        let unnamed = EbsLeases::of([lease("n4", |e| e.lost = named(9, &[]))].iter());
        assert_eq!(unnamed.index("any", true, false), Status::Red, "unnamed");
        assert_eq!(unnamed.index("any", false, false), Status::Green);
    }

    // docs/specs/ebs-health AC-2
    #[test]
    fn expired_and_revoked_leases_say_nothing() {
        let mut expired = lease("n1", |e| e.lost = named(1, &["u"]));
        expired.expires_at_millis = 1_000;
        let mut revoked = lease("n2", |e| e.degraded = true);
        revoked.revoked = true;
        let observed = [expired, revoked];
        let live = crate::health_route::LiveMembers {
            observed: &observed,
            local: None,
            now: Some(2_000),
        };
        assert_eq!(EbsLeases::of(live.iter()).cluster(), Status::Green);
    }

    // docs/specs/ebs-health AC-4
    #[test]
    fn presence_is_written_only_when_a_node_keeps_copies() {
        let mut out = Vec::new();
        presence(&mut out, 0).unwrap();
        assert!(out.is_empty());
        presence(&mut out, 4).unwrap();
        assert_eq!(
            out,
            b",\"ebs_indices_present\":true,\"ebs_indices_at_least\":4"
        );
    }
}
