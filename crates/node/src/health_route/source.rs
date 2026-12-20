//! The health service's membership and shard state inputs.

use oss_coordinator::cluster::health::IndexInput;

/// Borrowed membership for a local scrape.
pub struct LiveMembers<'a> {
    pub(super) observed: &'a [oss_format::NodeLease],
    pub(super) local: Option<&'a oss_format::NodeLease>,
    pub(super) now: Option<i64>,
}

impl<'a> LiveMembers<'a> {
    /// Iterates live observed leases and the local lease when it is absent from the snapshot.
    pub fn iter(&self) -> impl Iterator<Item = &'a oss_format::NodeLease> + Clone {
        let now = self.now;
        self.observed
            .iter()
            .chain(self.local)
            .filter(move |lease| now.is_none_or(|time| !lease.is_expired_at(time)))
    }
}

/// What a health answer is made from.
pub trait HealthSource: Send + Sync {
    /// The live nodes, or nothing when the control plane cannot be read.
    fn nodes(&self) -> Option<usize>;

    /// What the heads of `name` say.
    fn index(&self, name: &str) -> IndexInput;

    /// What the heads of `name` say, and how many of its shards writers'
    /// leases hold short of copies (docs/specs/ebs-settings).
    fn index_short(&self, name: &str) -> (IndexInput, usize) {
        (self.index(name), 0)
    }

    /// [`HealthSource::index_short`], and whether the index is on node
    /// disks with its status from what live leases say of such indices
    /// (docs/specs/ebs-health); by default a plain index.
    fn index_ebs(&self, name: &str) -> (IndexInput, usize, super::ebs::IndexEbs) {
        let (input, short) = self.index_short(name);
        (input, short, super::ebs::IndexEbs::default())
    }

    /// How many shards every live writer's lease holds short of copies.
    fn short_total(&self) -> usize {
        0
    }

    /// The live nodes' leases, or nothing when the control plane cannot be read.
    fn members(&self) -> Option<Vec<oss_format::NodeLease>>;

    /// Passes the held membership to a bounded reader. False means unavailable.
    fn visit_members(&self, read: &mut dyn FnMut(LiveMembers<'_>)) -> bool {
        let Some(members) = self.members() else {
            return false;
        };
        read(LiveMembers {
            observed: &members,
            local: None,
            now: None,
        });
        true
    }
}
