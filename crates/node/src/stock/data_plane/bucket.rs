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
//! serverless role: the base is the stock members' own. No
//! heartbeat, placement, hand-off, fleet refresh or dead-log pass runs:
//! the Java manager places copies, and the lease is renewed only as
//! [`super::fence`] allows.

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
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the engine opens shards with it")
    )]
    pub(crate) store: Arc<dyn BlobStore>,
    /// The register homes: the catalog in the projection, the rest in the
    /// store.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the engine opens shards with it")
    )]
    pub(crate) registers: MetaRegisters,
    /// The index descriptors and change stripes of the applied state.
    #[expect(dead_code, reason = "the engine opens shards with it")]
    pub(crate) projection: Arc<Projection>,
    /// The lease clock.
    #[expect(dead_code, reason = "the engine opens shards with it")]
    pub(crate) clock: Arc<dyn LeaseClock>,
    /// The leases.
    pub(crate) membership: Arc<Membership>,
    /// The shard heads, taken by CAS and fenced by the leases.
    #[expect(dead_code, reason = "the engine opens shards with it")]
    pub(crate) heads: Arc<ShardHeadStore>,
    /// The shards this process writes.
    #[expect(dead_code, reason = "the engine opens shards with it")]
    pub(crate) names: Arc<ShardNames>,
    /// The node write log's committer.
    pub(crate) committer: Arc<NodeLogCommitter>,
    /// The lease as the write log keeps it.
    pub(crate) keeper: Arc<LeaseKeeper>,
    /// The stock ephemeral id, the lease's.
    #[expect(dead_code, reason = "the engine opens shards with it")]
    pub(crate) ephemeral: String,
    /// This process's first write-log epoch.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the engine opens shards with it")
    )]
    pub(crate) first_epoch: u64,
}

impl Bucket {
    /// Opens the store `config` names and enrols the lease: one write.
    ///
    /// # Errors
    ///
    /// A store that cannot be built, or as [`Bucket::over`].
    pub(crate) fn open(
        config: Arc<NodeConfig>,
        (ephemeral, advertise): (&str, &str),
    ) -> Result<Self, String> {
        let store = support::store_of(&config.store).map_err(|e| e.to_string())?;
        Self::over(config, store, (ephemeral, advertise))
    }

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
        let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
        let membership =
            leases::membership((&config, &registers), &store, &clock, MAX_MEMBERS).map_err(text)?;
        let inherited = leases::epochs(&config, &membership, Duration::ZERO).map_err(text)?;
        let first_epoch = support::next_epoch(&inherited);
        let mut lease = support::own_lease(&config, ephemeral, advertise, &inherited);
        // No serverless role: the Java manager routes to the member, and no
        // serverless node may route to it or count it as a peer.
        lease.set_roles(std::iter::empty());
        let oracle = Arc::new(LivenessOracle::new(Arc::clone(&membership)));
        let heads = support::head_store((&config, &registers), &store, &clock, &oracle, None)
            .map_err(text)?;
        let names = Arc::new(ShardNames::default());
        let log = NodeLogStore::new(Arc::clone(&store), &config.base, &config.node_id)
            .map_err(|e| format!("the node write log: {e}"))?;
        let load = Arc::new(LoadReport::default());
        // Ready from the start: a member warms no page cache before serving.
        let readiness = Arc::new(crate::lifecycle::Readiness::new());
        let mut first = lease.clone();
        let keeper = Arc::new(LeaseKeeper::new(
            support::lease_writer(&membership, lease, &load, &readiness),
            log.clone(),
            inherited,
        ));
        let committer = Arc::new(NodeLogCommitter::new(
            log,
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
            first_epoch,
        })
    }

    /// The lease as the fence drives it, letting go through `release`.
    pub(crate) fn lease(&self, release: Releaser) -> Lease {
        let every = self.config.renew_every();
        Lease {
            membership: Arc::clone(&self.membership),
            keeper: Arc::clone(&self.keeper),
            committer: Arc::clone(&self.committer),
            // No fleet refresh runs: the refresh period is never asked about.
            cadence: Mutex::new(Cadence::new(every, every, Instant::now())),
            release,
        }
    }
}

/// The bucket node lease, renewed at its own pace while the fence holds.
pub(crate) struct Lease {
    membership: Arc<Membership>,
    keeper: Arc<LeaseKeeper>,
    committer: Arc<NodeLogCommitter>,
    cadence: Mutex<Cadence>,
    release: Releaser,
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

impl Fenced for Lease {
    fn renew_if_due(&self, now: Instant) {
        let due = {
            let mut cadence = self.cadence.lock().unwrap_or_else(PoisonError::into_inner);
            renew::due(&mut cadence, now, &self.membership)
        };
        if due {
            renew::report(self.keeper.renew(&self.committer));
        }
    }

    fn take_revoked(&self) -> bool {
        self.membership.take_revoked()
    }

    fn release(&self, why: Release) {
        (self.release)(why);
    }
}

#[cfg(test)]
#[path = "bucket_tests.rs"]
mod tests;
