//! The role as a bulk target: items bound for a shard held here are applied
//! and staged as a group, the rest are forwarded to their owner.

use oss_rest::Exception;
use oss_writer::bulk::{GroupJob, IndexInfo, ItemResult, Owner, Planned, Purpose, Target};
use oss_writer::index::{Refused, Written};

use super::{Failure, WriterRole, fanout};

/// A bulk request's view of a [`WriterRole`].
pub struct RoleTarget<'r> {
    role: &'r WriterRole,
    auto: Option<&'r crate::doc_route::auto_create::RequestCreate>,
    /// Where the names the items give are served; none places nothing.
    place: Option<&'r dyn oss_rest::ItemPlace>,
    /// What every slice of the request shares while groups are held.
    bulk: super::hold::BulkHold,
}

impl<'r> RoleTarget<'r> {
    /// A target over `role`.
    pub fn new(role: &'r WriterRole) -> Self {
        Self {
            role,
            auto: None,
            place: None,
            bulk: super::hold::BulkHold::start(),
        }
    }

    /// The same, making an index a write names that is not there, as `auto` allows.
    #[must_use]
    pub fn with_auto_create(
        mut self,
        auto: Option<&'r crate::doc_route::auto_create::RequestCreate>,
    ) -> Self {
        self.auto = auto;
        self
    }

    /// The same, refusing an item whose name `place` refuses.
    #[must_use]
    pub fn with_place(mut self, place: Option<&'r dyn oss_rest::ItemPlace>) -> Self {
        self.place = place;
        self
    }
}

impl Target for RoleTarget<'_> {
    fn index(&mut self, name: &str) -> Option<IndexInfo> {
        self.role.routes.index(name)
    }

    fn resolve(&mut self, name: &str) -> Result<Option<IndexInfo>, Exception> {
        // A bulk item's status follows its exception (`lookup_status`): a
        // placement refusal is a 400, as every one is today.
        if let Some(place) = self.place {
            place.place(name).map_err(|(_status, e)| e)?;
        }
        self.role.routes.resolve(name, Purpose::Write)
    }

    fn auto_create(&mut self, name: &str) -> Result<bool, (u16, Exception)> {
        self.auto.map_or(Ok(false), |auto| auto.create(name))
    }

    fn owner(&mut self, index: &IndexInfo, shard: u32) -> Owner {
        self.role.owner(index, shard)
    }

    /// One item, staged on its own; a bulk applies groups through
    /// [`Target::apply_group`], so this is the one-item case. A write that
    /// could not be made durable is reported as a conflict carrying why.
    fn apply(
        &mut self,
        index: &IndexInfo,
        shard: u32,
        item: &Planned<'_>,
    ) -> Result<Written, Refused> {
        match self
            .role
            .group(index, shard, std::slice::from_ref(item))
            .pop()
        {
            Some(Ok(written)) => Ok(written),
            Some(Err(Failure::Refused(refused))) => Err(refused),
            Some(Err(
                Failure::Unavailable(reason) | Failure::Throttled(reason) | Failure::Moved(reason),
            )) => Err(Refused::Conflict(reason)),
            Some(Err(Failure::Diverted(..))) => Err(Refused::Conflict(
                "the index is migrating: write through its alias again".to_owned(),
            )),
            None => Err(Refused::Conflict("no outcome".to_owned())),
        }
    }

    fn apply_group(
        &mut self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        self.role.apply_entered(index, shard, group)
    }

    /// Applies the slice's groups together, so their records share the log
    /// window they wait for: a bulk over many shards takes one window, not
    /// one a shard. As many at once as the limiter has room to admit, at
    /// most `fanout::SLICE_THREADS` more threads a slice and
    /// `fanout::NODE_THREADS` a node. Answers are kept in the order of
    /// the jobs.
    fn dispatch(&mut self, jobs: &[GroupJob<'_>]) -> Vec<Vec<ItemResult>> {
        let role = self.role;
        // The request's hold: one window, one client, and one share of the
        // node's places for all of its slices.
        let bulk = &self.bulk;
        // Only a local group takes the limiter's room; a forwarded one is
        // admitted on the node that owns it.
        let forwarded = jobs
            .iter()
            .filter(|job| matches!(job.owner, Owner::Node(_)))
            .count();
        let room = role.admission_room();
        // The groups applied here stay within that room, so a bulk is not
        // refused by its own groups; forwarded ones widen the fan-out only.
        let gate = fanout::Gate::new(room.unwrap_or(usize::MAX));
        let room = room.map(|room| room.saturating_add(forwarded));
        fanout::fan_out(
            jobs,
            fanout::width(jobs.len(), room),
            &role.fanout_threads,
            fanout::NODE_THREADS,
            &|job| match &job.owner {
                Owner::Local => {
                    let _pass = gate.enter();
                    role.apply_entered(job.index, job.shard, job.group)
                }
                Owner::Node(node) => role.forward_from(bulk, node, job.index, job.shard, job.group),
            },
        )
    }

    fn refresh(&mut self, index: &IndexInfo, shard: u32) -> Result<(), String> {
        match self.role.owner(index, shard) {
            Owner::Local => self.role.refresh(index, shard),
            Owner::Node(node) => {
                let done = self.role.routes.refresh_remote(&node, index, shard);
                if done.is_err() {
                    self.role.unsteer(&index.uuid, shard);
                }
                done
            }
        }
    }

    fn forward(
        &mut self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        self.role.forward(node, index, shard, group)
    }
}
