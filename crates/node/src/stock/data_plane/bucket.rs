//! A stock member's object store, write log and bucket node lease (ADR
//! 0218's hosting amendment): what a serverless writer on the member
//! commits through and is fenced by. Built from boot's own builders, with
//! the index catalog served by the applied state's [`Projection`] and the
//! leases and shard heads in the object store.
//!
//! Only a member that serves a storage mode opens one; a member that does
//! not makes no object-store request. The lease's node id is the member's
//! `node.name`, so a restarted member takes up the epochs its last process
//! left, and its ephemeral id the stock ephemeral id, so a successor
//! revokes exactly the process that left the cluster. The lease names no
//! serverless role unless it holds copies (`search`, for an `ebs` index's
//! copy holders); the base is the stock members' own, recorded as a stock
//! cluster's. No heartbeat, placement, hand-off or dead-log pass runs: the
//! Java manager places copies, and the lease is renewed only as
//! [`super::fence`] allows. While it holds, the member reads the fleet's
//! leases each refresh period, as a serverless node does: an `ebs` shard's
//! quorum log peers and copy holders are picked from them, and the lowest
//! live member writes the lease digest the others read, so every member
//! takes part (one index read and a digest a member a period).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_blob::state::StateStore;
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseClock, LivenessOracle, Membership, SystemClock};
use oss_writer::log::{LeaseKeeper, NodeLogCommitter, NodeLogStore};

use super::fence::{Fenced, Release};
use super::projection::Projection;
use crate::boot::config::write_limit::log_window;
use crate::boot::renew::{self, Cadence};
use crate::boot::{NodeConfig, leases, support};
use crate::meta_registers::MetaRegisters;
use crate::quorum_replica::ReplicaSlot;
use crate::writer::{HeadAdmission, LoadReport, ShardNames};

/// The most members whose leases the bucket holds: a stock cluster's Rust
/// data nodes.
const MAX_MEMBERS: usize = 256;

/// What lets go of the member's shards when the fence says so.
pub(crate) type Releaser = Box<dyn Fn(Release) + Send + Sync>;

/// The member's bucket: its store, catalog home, lease and write log.
pub(crate) struct Bucket {
    /// The node's configuration, read from the member's node settings.
    pub(crate) config: Arc<NodeConfig>,
    /// The object store.
    pub(crate) store: Arc<dyn BlobStore>,
    /// The register homes: the catalog in the projection, the rest in the
    /// store.
    pub(crate) registers: MetaRegisters,
    /// The index descriptors and change stripes of the applied state.
    pub(crate) projection: Arc<Projection>,
    /// The lease clock.
    pub(crate) clock: Arc<dyn LeaseClock>,
    /// The leases.
    pub(crate) membership: Arc<Membership>,
    /// The shard heads, taken by CAS and fenced by the leases.
    pub(crate) heads: Arc<ShardHeadStore>,
    /// The shards this process writes.
    pub(crate) names: Arc<ShardNames>,
    /// The node write log's committer.
    pub(crate) committer: Arc<NodeLogCommitter>,
    /// The lease as the write log keeps it.
    pub(crate) keeper: Arc<LeaseKeeper>,
    /// The stock ephemeral id, the lease's.
    pub(crate) ephemeral: String,
    /// The node's write log, the quorum log's committer's too.
    pub(crate) log: NodeLogStore,
    /// Whether the member serves, as its lease says: a member whose
    /// local-copy disk is lost names no `search` role.
    pub(crate) readiness: Arc<crate::lifecycle::Readiness>,
    /// What the lease reports of this process.
    load: Arc<LoadReport>,
    /// The node pack collector's thread, once started.
    pub(crate) collector: std::sync::OnceLock<crate::boot::renew::Renewal>,
    /// The thread settling the epochs an earlier process left, once started.
    pub(crate) log_upkeep: std::sync::OnceLock<crate::boot::renew::Renewal>,
    /// The dead leases naming epochs the lease's last fleet read found.
    pub(crate) departed: Arc<super::departed::DeadSeen>,
    /// This process's first write-log epoch.
    pub(crate) first_epoch: u64,
}

impl Bucket {
    /// The bucket over `store`: reads the epochs an earlier process of the
    /// node left in its lease (one read), then enrols the lease (one write).
    ///
    /// # Errors
    ///
    /// The lease not readable or not written, or a write log that cannot
    /// be named.
    pub(crate) fn over(
        config: Arc<NodeConfig>,
        store: Arc<dyn BlobStore>,
        (ephemeral, advertise): (&str, &str),
    ) -> Result<Self, String> {
        let text = |e: crate::boot::BootError| e.to_string();
        let projection = Arc::new(Projection::new(&config.base));
        let registers = MetaRegisters::catalog_in(Arc::clone(&projection) as Arc<dyn StateStore>);
        formed(&registers, &store, &config.base)?;
        let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
        let membership =
            leases::membership((&config, &registers), &store, &clock, MAX_MEMBERS).map_err(text)?;
        let inherited = leases::epochs(&config, &membership, Duration::ZERO).map_err(text)?;
        let first_epoch = support::next_epoch(&inherited, clock.now_millis());
        let mut lease = support::own_lease(&config, ephemeral, advertise, &inherited);
        // A member runs no route node's check of the stock cluster.
        lease.caps.stock_route = false;
        // The Java manager routes to the member, and no serverless node
        // shares its bucket (`formed`). A member that holds copies names
        // `search`, as the copy gate, peer reads and repair pick holders by
        // it; else it names no role.
        let holds = config
            .local_copy
            .as_ref()
            .is_some_and(|c| c.confirm.is_some());
        lease.set_roles(holds.then_some(oss_cluster::placement::ROLE_SEARCH.to_owned()));
        let oracle = Arc::new(LivenessOracle::new(Arc::clone(&membership)));
        let heads = support::head_store((&config, &registers), &store, &clock, &oracle, None)
            .map_err(text)?;
        let names = Arc::new(ShardNames::default());
        let log = NodeLogStore::new(Arc::clone(&store), &config.base, &config.node_id)
            .map_err(|e| format!("the node write log: {e}"))?;
        let load = Arc::new(LoadReport::default());
        // Announced before the lease is first written, so no peer picks a
        // process that would refuse its epochs.
        load.set_quorum_log(config.quorum_log.is_some_and(|q| q.writes));
        // Ready from the start, as a member warms no page cache and stamps
        // no reader ramp; its local-copy disk marked when it keeps one.
        let readiness = Arc::new(crate::lifecycle::Readiness::new());
        support::mark_disk(&readiness, &config);
        let mut first = lease.clone();
        let keeper = Arc::new(LeaseKeeper::new(
            support::lease_writer(&membership, lease, &load, &readiness),
            log.clone(),
            inherited,
        ));
        let committer = Arc::new(NodeLogCommitter::new(
            log.clone(),
            first_epoch,
            Box::new(Arc::clone(&keeper)),
            Box::new(HeadAdmission::new(
                Arc::clone(&heads),
                Arc::clone(&names),
                &config.node_id,
                ephemeral,
            )),
            log_window::committer(&config),
        ));
        readiness.stamp(&mut first);
        load.stamp(&mut first);
        leases::enrol(&membership, &first, Duration::ZERO).map_err(text)?;
        // The fleet is read once now, as a serverless node's start does: a
        // member promoted before its first period would otherwise know no
        // holder but itself. A failed read is asked of the lease's first
        // tick, which would otherwise wait a whole period.
        if let Err(e) = membership.refresh() {
            membership.request_refresh();
            oss_obs::warn!(
                "stock member fleet read failed",
                why = e.to_string().as_str()
            );
        }
        Ok(Self {
            config,
            store,
            registers,
            projection,
            clock,
            membership,
            heads,
            names,
            committer,
            keeper,
            // ALLOC: the id, once a member.
            ephemeral: ephemeral.to_owned(),
            log,
            readiness,
            load,
            collector: std::sync::OnceLock::new(),
            log_upkeep: std::sync::OnceLock::new(),
            departed: Arc::default(),
            first_epoch,
        })
    }

    /// The lease as the fence drives it, letting go through `release`;
    /// `holding` says whether the fence holds, for the writers' standing.
    pub(crate) fn lease(&self, release: Releaser, holding: Arc<AtomicBool>) -> Lease {
        let every = self.config.renew_every();
        Lease {
            membership: Arc::clone(&self.membership),
            keeper: Arc::clone(&self.keeper),
            committer: Arc::clone(&self.committer),
            cadence: Mutex::new(Cadence::new(
                every,
                self.config.refresh_every(),
                Instant::now(),
            )),
            release,
            holding,
            load: Arc::clone(&self.load),
            readiness: Arc::clone(&self.readiness),
            replica: None,
            members: None,
            departed: Arc::clone(&self.departed),
        }
    }
}

/// Records the bucket as a stock cluster's (ADR 0218 section 3, principle 5), or checks that
/// it is one: one read of the cluster register at each start, and one
/// write in the bucket's life. A serverless node refuses a bucket so
/// recorded, and a member refuses one a serverless node formed.
///
/// # Errors
///
/// The register not readable or written, or recorded by a serverless node.
fn formed(registers: &MetaRegisters, store: &Arc<dyn BlobStore>, base: &str) -> Result<(), String> {
    let register = registers
        .cluster_config(Arc::clone(store), base)
        .map_err(|e| format!("the cluster register: {e}"))?;
    // ALLOC: one buffer at start; written, a control character takes six bytes.
    let mut buf = vec![0u8; 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    let read = register
        .read(&mut buf)
        .map_err(|e| format!("the cluster register: {e}"))?;
    // A stock member keeps every family in the bucket, so nothing asks it.
    let no = || Ok(false);
    let homes = crate::boot::formation::Homes {
        catalog_on_group: false,
        members_on_group: false,
        bucket_catalog: &no,
        bucket_members: &no,
        shards_on_group: false,
        bucket_shards: &no,
        stock: true,
    };
    crate::boot::formation::settle(&register, read, &homes, &mut buf)
}

/// The bucket node lease, renewed at its own pace while the fence holds.
pub(crate) struct Lease {
    membership: Arc<Membership>,
    keeper: Arc<LeaseKeeper>,
    committer: Arc<NodeLogCommitter>,
    cadence: Mutex<Cadence>,
    release: Releaser,
    holding: Arc<AtomicBool>,
    load: Arc<LoadReport>,
    readiness: Arc<crate::lifecycle::Readiness>,
    /// The quorum log replica whose state each renewal reports.
    replica: Option<Arc<ReplicaSlot>>,
    /// The members the applied cluster state lists, by `node.name` and
    /// ephemeral id, and the ones last found missing from the view.
    members: Option<(Members, Mutex<Vec<Member>>)>,
    /// Where each fleet read leaves the dead leases naming epochs.
    departed: Arc<super::departed::DeadSeen>,
}

/// A member as the cluster state lists it: `node.name` and ephemeral id.
pub(crate) type Member = (String, String);

/// The members (`node.name`, ephemeral id) the applied cluster state lists.
pub(crate) type Members = Box<dyn Fn() -> Vec<Member> + Send + Sync>;

/// The `members` whose process this fleet view holds no live lease of: a
/// member started, or started again, since the view was read.
pub(crate) fn unseen(members: Vec<Member>, leases: &[oss_format::NodeLease]) -> Vec<Member> {
    members
        .into_iter()
        .filter(|(name, ephemeral)| {
            !leases
                .iter()
                .any(|l| &l.node_id == name && &l.ephemeral_id == ephemeral && !l.revoked)
        })
        // ALLOC: the members missing, at most the cluster's members.
        .collect()
}

impl Lease {
    /// How often the fence wakes at the least.
    pub(crate) fn tick(&self) -> Duration {
        self.cadence
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tick_every()
    }
}

impl Lease {
    /// This lease, reporting at each renewal whether `replica` takes other
    /// writers' appends: peers are picked only while it does.
    pub(crate) fn advertising(mut self, replica: Arc<ReplicaSlot>) -> Self {
        self.replica = Some(replica);
        self
    }

    /// This lease, reading the fleet again before its period once the
    /// applied state lists a member the view holds no lease of: a serverless
    /// node announces itself to its peers at start, and a member's peers
    /// learn of it from the cluster state instead.
    pub(crate) fn watching(mut self, members: Members) -> Self {
        self.members = Some((members, Mutex::new(Vec::new())));
        self
    }

    /// The members the applied state lists that the view does not know,
    /// when one of them was not asked about already: one read a member
    /// started or started again, and none while the same members stay
    /// unknown. A view knowing them all forgets what it asked.
    fn members_unseen(&self) -> Option<Vec<Member>> {
        let (members, asked) = self.members.as_ref()?;
        let missing = unseen(members(), &self.membership.current());
        let mut asked = asked.lock().unwrap_or_else(PoisonError::into_inner);
        if missing.is_empty() {
            asked.clear();
            return None;
        }
        missing
            .iter()
            .any(|m| !asked.contains(m))
            .then_some(missing)
    }

    /// Reads the fleet's leases when the refresh period is up, a peer asked
    /// for it, this member's digest is due, or the applied state lists a
    /// member the view does not know: an index read and a digest each
    /// period, as a serverless node's (`oss_cluster` lease refresh), and
    /// one a member started. A member started again is read whatever copy
    /// of its earlier process the view holds. A failed read is not noted,
    /// so the next tick tries again.
    fn refresh_fleet(&self, now: Instant) {
        let due = self
            .cadence
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refresh_due(now);
        let unseen = self.members_unseen();
        if !(due
            || unseen.is_some()
            || self.membership.take_refresh_request()
            || self.membership.digest_due())
        {
            return;
        }
        if let Some(missing) = &unseen {
            // The copy held of an earlier process of a member listed now
            // would be kept unread for most of its lifetime.
            for lease in self.membership.current().iter() {
                if missing.iter().any(|(name, ephemeral)| {
                    *name == lease.node_id && *ephemeral != lease.ephemeral_id
                }) {
                    self.membership.forget_held_copy(&lease.ephemeral_id);
                }
            }
        }
        match self.membership.refresh() {
            Ok(refreshed) => {
                self.departed.set(refreshed.dead_with_epochs);
                self.cadence
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .refreshed(now);
                if let (Some(missing), Some((_, asked))) = (unseen, &self.members) {
                    *asked.lock().unwrap_or_else(PoisonError::into_inner) = missing;
                }
            }
            Err(e) => oss_obs::warn!(
                "stock member fleet read failed",
                why = e.to_string().as_str()
            ),
        }
    }
}

impl Fenced for Lease {
    fn renew_if_due(&self, now: Instant) {
        // Called only while the fence holds.
        self.holding.store(true, Ordering::Release);
        let due = {
            let mut cadence = self.cadence.lock().unwrap_or_else(PoisonError::into_inner);
            renew::due(&mut cadence, now, &self.membership)
        };
        if due {
            if let Some(replica) = &self.replica {
                self.load.set_quorum(replica.advertises());
            }
            // The lease withdraws `search` once the local-copy disk is
            // lost: a look at one file beside the copies, no request.
            self.readiness.probe_disk();
            renew::report(self.keeper.renew(&self.committer));
        }
        self.refresh_fleet(now);
    }

    fn take_revoked(&self) -> bool {
        self.membership.take_revoked()
    }

    fn release(&self, why: Release) {
        self.holding.store(false, Ordering::Release);
        (self.release)(why);
    }
}

#[cfg(test)]
#[path = "bucket_tests.rs"]
mod tests;
