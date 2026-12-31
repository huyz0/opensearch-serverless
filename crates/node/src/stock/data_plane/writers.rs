//! The serverless engine behind a member's `hybrid` and `ebs` copies (ADR
//! 0218's hosting amendment): a primary is a serverless writer shard held
//! on the member's write log and fenced by its shard head; a replica holds
//! nothing yet, and becomes a writer when promoted. Built from boot's own
//! builders over the member's [`Bucket`], never from `assemble()`.
//!
//! What the engine reads of an index comes from the applied state: the
//! stock catalog's views, projected into the descriptors the writer opens
//! by ([`Projection`]). The manager places copies, so no shard is handed
//! off, handed back, evicted or put to sleep here: a primary is held until
//! its copy closes, and a close publishes it in full and gives its head
//! back, so the next primary takes it at once with every acknowledged
//! write.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::stats::Counted;
use oss_blob::BlobStore;
use oss_cluster::Membership;
use oss_mem::{MemoryBudget, Pool};
use oss_meta::DeleteMode;
use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::client::Client;
use oss_transport::exception::RemoteException;

use super::super::catalog::{Catalog, settings::BucketRecords};
use super::super::shard_actions::{SearchAsk, Searched, refuse};
use super::bucket::Bucket;
use super::ebs::Ebs;
use super::engine::Engine;
use super::fence::Release;
use super::gate::{Gated, Grown, Primaries, gate_growth, later, lock, shard_number, stand};
use super::plan::Assigned;
use super::projection::Projection;
use super::refresh::refresh_every;
use super::search::Searcher;
use super::signed::Signed;
use crate::assemble_writer::{Writer, role};
use crate::boot::support::{INCARNATION_WINDOW, READ_BUFFER, REPLAY_BUFFER};
use crate::bulk_handler::BulkHandler;
use crate::descriptor_routes::DescriptorRoutes;
use crate::read_forward::GetHandler;
use crate::writer::{
    Closed, DescriptorIncarnation, HeadOpener, PublishTimer, ShardOpener, Takeover, WriterRole,
};

/// How often, and how long, a hold refused by a head the applied state's
/// own member still holds is tried again: that member closes the copy on
/// the same state, and each refusal reported spends one of the manager's
/// few allocation retries.
const HOLD_TRIES: u32 = 20;
const HOLD_PAUSE: Duration = Duration::from_millis(250);

/// The first and the longest wait before an owed close is tried again.
const CLOSE_FIRST: Duration = Duration::from_secs(1);
const CLOSE_LONGEST: Duration = Duration::from_secs(60);

/// An owed close: when it is next tried, and the wait after that.
struct Owed {
    at: Instant,
    wait: Duration,
}

/// The member's writers: one role for every primary held here.
pub(crate) struct Writers {
    /// The writer role every primary held here writes through.
    pub(crate) role: Arc<WriterRole>,
    /// The member's memory, whose `writer_shards` pool its shards fill.
    budget: MemoryBudget,
    catalog: Catalog,
    projection: Arc<Projection>,
    membership: Arc<Membership>,
    bulk: BulkHandler,
    get: GetHandler,
    primaries: Primaries,
    /// How often a hold refused by a listed holder is tried.
    hold_tries: u32,
    /// The reader of every copy held here.
    searcher: Searcher,
    /// Shards whose close kept them held, by (index UUID, shard): closed
    /// again, each wait twice the last up to [`CLOSE_LONGEST`], until given
    /// back.
    closing: Mutex<BTreeMap<(String, u32), Owed>>,
    /// Held while the catalog is applied, refreshed and projected for an
    /// open: copies open at once, and a projection of views read before
    /// another open's refresh would drop the index that refresh found.
    projecting: Mutex<()>,
    _publish: PublishTimer,
    /// What runs for `ebs` shards, on a member serving them; dropped after
    /// the publish timer, as the writers stop.
    ebs: Option<Ebs>,
}

impl Writers {
    /// The writers over `bucket`, refusing every write while `holding` is
    /// false or the member's lease has run out by its own clock; on a
    /// member serving `ebs`, with what its shards run ([`Ebs`]), its calls
    /// to other members signed by `signed` over `client`.
    ///
    /// # Errors
    ///
    /// The node's memory split not fitting, the descriptor store not
    /// built, or what `ebs` shards run not wired.
    pub(crate) fn over(
        bucket: &Bucket,
        (holding, growth): Grown,
        signing: Option<(&Signed, &Arc<Client>)>,
    ) -> Result<Self, String> {
        let config = &bucket.config;
        let store = &bucket.store;
        let descriptors = || {
            bucket
                .registers
                .descriptors(Arc::clone(store), &config.base, DeleteMode::Tombstone)
                .map_err(|e| format!("the index descriptors: {e}"))
        };
        let catalogue = Arc::new(descriptors()?);
        let takeover = Takeover::from_leases(
            &bucket.registers,
            Arc::clone(store),
            &config.base,
            &config.node_id,
            i64::try_from(bucket.first_epoch).unwrap_or(i64::MAX),
            REPLAY_BUFFER,
        );
        // The quorum log's reader is given to the takeover's predecessors
        // once the writer is built; the takeover itself moves into the opener.
        let predecessors = Arc::clone(&takeover.predecessors);
        let opener = HeadOpener::new(
            Arc::clone(&bucket.heads),
            Arc::clone(&catalogue),
            Arc::clone(store),
            &config.base,
            &config.node_id,
            &bucket.ephemeral,
            READ_BUFFER,
        )
        .with_takeover(takeover)
        .with_open_from_logged(config.commit_logged.opens())
        .with_read_fanout(config.read_fanout());
        let primaries = Primaries::default();
        let opener = Gated {
            inner: opener,
            primaries: Arc::clone(&primaries),
        };
        let routes: Arc<dyn crate::writer::Routes> =
            Arc::new(DescriptorRoutes::new(descriptors()?, READ_BUFFER));
        let mut node = crate::boot::config::apply::assembly(config, false);
        node.registers = bucket.registers.clone();
        // The manager places copies: nothing here moves or sleeps one.
        node.hibernate_after_millis = 0;
        node.give_back_after_millis = 0;
        node.evict_after_millis = 0;
        node.hand_off = false;
        node.hand_back = false;
        // A member reserves each shard's memory before it opens (ADR 0219).
        node.reserve_shards = true;
        let budget =
            MemoryBudget::new(&config.member_budget().map_err(|e| format!("memory: {e}"))?);
        let role = role(
            &node,
            store,
            &budget,
            Writer {
                committer: Arc::clone(&bucket.committer),
                routes: Arc::clone(&routes),
                opener: Some(Arc::new(opener) as Arc<dyn ShardOpener>),
                names: Some(Arc::clone(&bucket.names)),
                incarnation: Some((
                    Arc::new(DescriptorIncarnation::new(catalogue)),
                    INCARNATION_WINDOW,
                )),
                buckets: None,
            },
        );
        stand(&role, bucket, holding);
        let searcher = Searcher::build(&node, &bucket.registers, store, &budget)?;
        let _ = role.set_commit_sink(searcher.sink());
        gate_growth(&role, growth)?;
        searcher.open_empty_for(&role);
        let ebs = match (signing, searcher.local_copies()) {
            (Some(signing), Some(copies)) => {
                Ebs::wire(bucket, (&role, copies, &budget), predecessors, signing)?
            }
            _ => None,
        };
        let publish = PublishTimer::spawn(Arc::clone(&role), node.publish_every);
        let records: Arc<dyn BlobStore> = Arc::clone(store);
        Ok(Self {
            bulk: BulkHandler::new(Arc::clone(&role), routes, &config.node_id),
            get: GetHandler::new(Arc::clone(&role), &config.node_id),
            role,
            budget,
            catalog: Catalog::new(Arc::new(BucketRecords::new(records, &config.base))),
            projection: Arc::clone(&bucket.projection),
            membership: Arc::clone(&bucket.membership),
            primaries,
            hold_tries: HOLD_TRIES,
            searcher,
            closing: Mutex::default(),
            projecting: Mutex::default(),
            _publish: publish,
            ebs,
        })
    }

    /// What runs for `ebs` shards (the quorum log's committer and readers),
    /// on a member serving them.
    pub(crate) fn ebs(&self) -> Option<&Ebs> {
        self.ebs.as_ref()
    }

    /// The member's memory budget.
    pub(crate) fn budget(&self) -> &MemoryBudget {
        &self.budget
    }

    /// What lets go of every shard when the fence says so: off the fence's
    /// thread, so a slot held through a slow append does not hold up the
    /// renewal. Stopping lets go of nothing: the data plane closes every
    /// copy first, giving its head back.
    pub(crate) fn releaser(&self) -> super::bucket::Releaser {
        let role = Arc::clone(&self.role);
        Box::new(move |why: Release| {
            if why == Release::Stopping {
                return;
            }
            let role = Arc::clone(&role);
            let spawned = std::thread::Builder::new()
                .name("stock-release".into())
                .spawn(move || {
                    let held = role.release_all();
                    oss_obs::warn!(
                        "stock member let go of its shards",
                        why = why.why(),
                        shards = held
                    );
                });
            if let Err(e) = spawned {
                oss_obs::error!("stock release thread not started", why = &e.to_string());
            }
        })
    }

    /// Closes shard `shard` of index `uuid`: whether it is let go of.
    fn close_one(&self, uuid: &str, shard: u32) -> bool {
        match self.role.close_shard(uuid, shard) {
            Closed::Kept(why) => {
                oss_obs::warn!(
                    "stock shard kept held after its close",
                    index_uuid = uuid,
                    shard = shard,
                    why = why.as_str()
                );
                false
            }
            Closed::GivenBack | Closed::NotHeld | Closed::Released => true,
        }
    }

    /// Tries each owed close due at `now` again.
    fn tidy_at(&self, now: Instant) {
        // ALLOC: the closes due, few and short-lived.
        let due: Vec<(String, u32)> = lock(&self.closing)
            .iter()
            .filter(|(_, owed)| owed.at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for (uuid, shard) in due {
            let given = self.close_one(&uuid, shard);
            let mut closing = lock(&self.closing);
            if given {
                closing.remove(&(uuid, shard));
            } else if let Some(owed) = closing.get_mut(&(uuid, shard)) {
                owed.wait = owed.wait.saturating_mul(2).min(CLOSE_LONGEST);
                owed.at = later(owed.wait);
            }
        }
    }

    /// Whether `shard` of the index named `index` is a primary assigned
    /// here: a write or read of any other is refused before it reaches the
    /// writer.
    fn assigned(&self, index: &str, shard: i32) -> bool {
        u32::try_from(shard)
            .is_ok_and(|shard| lock(&self.primaries).contains_key(&(index.to_owned(), shard)))
    }
}

impl Engine for Writers {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if assigned.copy.primary {
            self.hold(state, assigned)
        } else {
            // A replica reads the bucket: nothing is held until promoted.
            self.index(state, assigned).map(|_| ())
        }
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.hold(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        let Ok(number) = shard_number(shard) else {
            return;
        };
        let uuid = shard.index.uuid.as_str();
        self.searcher.forget((&shard.index.name, uuid), number);
        lock(&self.primaries).remove(&(shard.index.name.clone(), number));
        if !self.close_one(uuid, number) {
            // ALLOC: one entry a shard whose close is owed.
            lock(&self.closing).insert(
                (uuid.to_owned(), number),
                Owed {
                    at: later(CLOSE_FIRST),
                    wait: CLOSE_FIRST,
                },
            );
        }
    }

    fn forget_deleted(&self, state: &ClusterState) {
        // ALLOC: the owed closes of indices this state deleted, few.
        let mut gone = Vec::new();
        lock(&self.closing).retain(|key, _| {
            let deleted = super::deleted::deleted(state, &key.0);
            if deleted {
                gone.push(key.clone());
            }
            !deleted
        });
        for (uuid, shard) in gone {
            self.role.deleted_shard(&uuid, shard);
        }
    }

    fn drop_deleted(&self, shard: &ShardId) {
        let Ok(number) = shard_number(shard) else {
            return;
        };
        let uuid = shard.index.uuid.as_str();
        self.searcher.forget((&shard.index.name, uuid), number);
        lock(&self.primaries).remove(&(shard.index.name.clone(), number));
        // No close owed for the deleted index is tried again: a late one
        // would publish into storage being reclaimed.
        lock(&self.closing).retain(|(owed, _), _| owed != uuid);
        self.role.deleted_shard(uuid, number);
    }

    fn tidy(&self) {
        self.tidy_at(Instant::now());
    }

    fn closes_at_once(&self) -> usize {
        self.role.close_threads()
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        // Only a primary open here now refreshes: one still waiting for its
        // head, or let go of when the fence did, is not held, and the
        // writer never opens, wakes or redirects a shard for a refresh.
        let index = shard.index.name.as_str();
        let number = u32::try_from(shard.id).map_err(|_| refuse::not_held(shard))?;
        let uuid = lock(&self.primaries)
            .get(&(index.to_owned(), number))
            .cloned();
        let info = self.role.index_info(index);
        let Some(info) = info.filter(|info| Some(&info.uuid) == uuid.as_ref()) else {
            return Err(refuse::not_held(shard));
        };
        if info.uuid != shard.index.uuid {
            return Err(refuse::not_held(shard));
        }
        match self.role.refresh_held(&info, number) {
            Ok(true) => Ok(()),
            Ok(false) => Err(refuse::not_held(shard)),
            // Let go of meanwhile, it is not held; else the publish failed.
            Err(_) if !self.role.held(&info.uuid, number) => Err(refuse::not_held(shard)),
            Err(why) => Err(refuse::illegal_state(format!(
                "a refresh of [{index}][{number}]: {why}"
            ))),
        }
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        let number = shard_number(shard).map_err(|_| refuse::not_held(shard))?;
        let uuid = shard.index.uuid.as_str();
        let described = self
            .role
            .index_info(&shard.index.name)
            .map(|info| info.uuid);
        if described.as_deref() != Some(uuid) {
            return Err(refuse::not_held(shard));
        }
        // A primary counts only what it published, never its replica-era read.
        let counted = if self.role.held(uuid, number) {
            self.role
                .newest_commit(uuid, number)
                .and_then(|manifest| Counted::of_manifest(&manifest))
        } else {
            self.searcher.counted(uuid, number)
        };
        Ok(super::stats::of_commit(counted, flags))
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        let number = u32::try_from(shard.id).ok()?;
        Some(self.role.held(&shard.index.uuid, number))
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        if !self.assigned(&request.index, request.shard) {
            return Err(refuse::not_held_named(
                &request.index,
                request.index_uuid.as_deref(),
                request.shard,
            ));
        }
        // Shards held here past the writer_shards pool: only deletes, which
        // a merge then reclaims, until merges, deletes or a copy moved away
        // give bytes back (ADR 0219).
        if self.role.shard_memory_full() && !request.operations.iter().all(|op| op.deletion) {
            // ALLOC: refusal path; one message.
            return Err(RemoteException::rejected(&format!(
                "[writer_shards] the open shards hold [{}] bytes of the [{}] the pool has; only \
                 deletes are taken until a merge, a delete or a moved copy gives some back",
                self.budget.in_use(Pool::WriterShards),
                self.budget.limit(Pool::WriterShards)
            )));
        }
        self.bulk.apply_bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        // A replica holds no writer, and a realtime get is the primary's:
        // the coordinator tries the next copy.
        if !self.assigned(&request.index, request.shard) {
            return Err(refuse::not_held_named(
                &request.index,
                request.index_uuid.as_deref(),
                request.shard,
            ));
        }
        self.get.answer(request.clone())
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        let index = ask.shard.index.name.as_str();
        let shard = u32::try_from(ask.shard.id).map_err(|_| refuse::not_held(ask.shard))?;
        // The reader finds the index by name: the copy's incarnation is
        // checked first, so a name deleted and created again is not read.
        let described = self.role.index_info(index).map(|info| info.uuid);
        if described.as_deref() != Some(ask.shard.index.uuid.as_str()) {
            return Err(refuse::not_held(ask.shard));
        }
        // A copy whose writer is elsewhere reads the register at most once
        // a refresh interval, and at least once a freshen ceiling; the
        // writer's own member takes each commit.
        if !self.role.held(&ask.shard.index.uuid, shard) {
            let every = refresh_every(&self.catalog, &ask.shard.index.uuid);
            self.searcher
                .freshen((index, &ask.shard.index.uuid), shard, every);
        }
        self.searcher.search(index, shard, ask)
    }
}

#[path = "writers_hold.rs"]
mod hold;

#[cfg(test)]
#[path = "writers_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "writers_refresh_tests.rs"]
mod refresh_tests;

#[cfg(test)]
#[path = "writers_restart_tests.rs"]
mod restart_tests;

#[cfg(test)]
#[path = "writers_stats_tests.rs"]
mod stats_tests;

#[cfg(test)]
#[path = "writers_ebs_tests.rs"]
mod ebs_tests;
