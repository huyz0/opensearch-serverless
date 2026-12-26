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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_cluster::lease::DeadOutcome;
use oss_cluster::{LeaseClock, Membership};
use oss_mem::MemoryBudget;
use oss_meta::DeleteMode;
use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_writer::bulk::IndexInfo;

use super::super::catalog::view::Record;
use super::super::catalog::{Catalog, settings::BucketRecords};
use super::super::shard_actions::{SearchAsk, Searched, refuse};
use super::bucket::Bucket;
use super::engine::Engine;
use super::fence::Release;
use super::gate::{Gated, Primaries, listed, lock, shard_number};
use super::plan::Assigned;
use super::projection::Projection;
use super::refresh::refresh_every;
use super::search::Searcher;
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

/// `wait` from now, or now when that cannot be told.
fn later(wait: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(wait).unwrap_or(now)
}

/// An owed close: when it is next tried, and the wait after that.
struct Owed {
    at: Instant,
    wait: Duration,
}

/// The member's writers: one role for every primary held here.
pub(crate) struct Writers {
    role: Arc<WriterRole>,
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
    _publish: PublishTimer,
}

impl Writers {
    /// The writers over `bucket`, refusing every write while `holding` is
    /// false or the member's lease has run out by its own clock.
    ///
    /// # Errors
    ///
    /// The node's memory split not fitting, or the descriptor store not
    /// built.
    pub(crate) fn over(bucket: &Bucket, holding: Arc<AtomicBool>) -> Result<Self, String> {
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
        .with_open_from_logged(config.commit_logged.opens());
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
        let budget = MemoryBudget::new(&config.budget().map_err(|e| format!("memory: {e}"))?);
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
        let publish = PublishTimer::spawn(Arc::clone(&role), node.publish_every);
        let records: Arc<dyn BlobStore> = Arc::clone(store);
        Ok(Self {
            bulk: BulkHandler::new(Arc::clone(&role), routes, &config.node_id),
            get: GetHandler::new(Arc::clone(&role), &config.node_id),
            role,
            catalog: Catalog::new(Arc::new(BucketRecords::new(records, &config.base))),
            projection: Arc::clone(&bucket.projection),
            membership: Arc::clone(&bucket.membership),
            primaries,
            hold_tries: HOLD_TRIES,
            searcher,
            closing: Mutex::default(),
            _publish: publish,
        })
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

    /// The index `assigned` names, as the writer opens it: the state's
    /// views projected first. A record that could not be read is read
    /// again, once.
    fn index(&self, state: &ClusterState, assigned: &Assigned) -> Result<IndexInfo, String> {
        let uuid = assigned.shard.index.uuid.as_str();
        let applied = self.catalog.apply(state);
        for failure in &applied.failures {
            oss_obs::warn!("stock catalog refused an index", why = &failure.to_string());
        }
        let views = self.catalog.views();
        let Some(view) = views.by_uuid(uuid) else {
            return Err(format!(
                "index [{}] with uuid [{uuid}] is not a hybrid or ebs index the applied state holds",
                assigned.shard.index.name
            ));
        };
        let views = if matches!(view.record, Record::Failed { .. }) {
            self.catalog.refresh(uuid).map_err(|e| e.to_string())?;
            self.catalog.views()
        } else {
            views
        };
        for skipped in self.projection.apply(&views) {
            if skipped.name == assigned.shard.index.name {
                return Err(skipped.why);
            }
        }
        let info = self
            .role
            .index_info(&assigned.shard.index.name)
            .ok_or_else(|| format!("index [{}] has no descriptor", assigned.shard.index.name))?;
        if info.uuid != uuid {
            return Err(format!(
                "index [{}] is described with uuid [{}], not [{uuid}]",
                info.name, info.uuid
            ));
        }
        Ok(info)
    }

    /// Holds `assigned`'s shard as its writer. A head another member
    /// holds is taken from a member the applied state no longer lists (its
    /// lease revoked first, so it can renew no more and a takeover replays
    /// its log); a listed holder is waited for a few seconds, as it closes
    /// the copy on this same state, unless its lease names a later process
    /// than the head, which the head store takes from at once.
    fn hold(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        let info = self.index(state, assigned)?;
        let shard = shard_number(&assigned.shard)?;
        lock(&self.closing).remove(&(info.uuid.clone(), shard));
        // ALLOC: one entry a primary assigned here.
        lock(&self.primaries).insert((info.name.clone(), shard), info.uuid.clone());
        let held = self.hold_info(state, &info, shard);
        if held.is_err() {
            // Not held: a write or read of it must not take its head.
            lock(&self.primaries).remove(&(info.name.clone(), shard));
        }
        held
    }

    /// Holds shard `shard` of `info`, as [`Self::hold`] says.
    fn hold_info(&self, state: &ClusterState, info: &IndexInfo, shard: u32) -> Result<(), String> {
        let mut tries: u32 = 0;
        let mut revoked = false;
        loop {
            let refused = match self.role.hold(info, shard) {
                Ok(()) => return Ok(()),
                Err(refused) => refused,
            };
            tries = tries.saturating_add(1);
            let Some(holder) = refused.holder.as_deref() else {
                return Err(refused.reason);
            };
            if tries >= self.hold_tries {
                return Err(refused.reason);
            }
            if !revoked && !listed(state, holder) {
                if !self.revoke_departed(holder) {
                    return Err(format!(
                        "{}; its holder [{holder}] left the cluster and its lease could not be \
                         revoked",
                        refused.reason
                    ));
                }
                revoked = true;
                oss_obs::warn!(
                    "stock member revoked a departed holder's lease",
                    holder = holder,
                    index = info.name.as_str(),
                    shard = shard
                );
            }
            std::thread::sleep(HOLD_PAUSE);
        }
    }

    /// Revokes the lease of `holder`, a member the applied state no longer
    /// lists, even unexpired: its renewal then fails and it lets go, and a
    /// takeover replays its log. Whether it can no longer renew. A renewal
    /// that lands first wins, so a live member is never revoked over it.
    fn revoke_departed(&self, holder: &str) -> bool {
        let lease = match self.membership.read(holder) {
            Ok(Some(lease)) => lease,
            Ok(None) => return true,
            Err(_) => return false,
        };
        matches!(
            self.membership.revoke_dead(holder, &lease.ephemeral_id),
            DeadOutcome::Revoked
                | DeadOutcome::Finished
                | DeadOutcome::Absent
                | DeadOutcome::Superseded
        )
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

/// Tells `role` its lease stands only while the fence holds and the lease
/// has not run out by its own clock: a write refused then opens no
/// write-log epoch, so it writes no lease the fence has let lapse.
fn stand(role: &WriterRole, bucket: &Bucket, holding: Arc<AtomicBool>) {
    let membership = Arc::clone(&bucket.membership);
    let clock: Arc<dyn LeaseClock> = Arc::clone(&bucket.clock);
    role.set_lease_standing(Arc::new(move || {
        holding.load(Ordering::Acquire) && membership.self_valid_at(clock.now_millis())
    }));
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

    fn tidy(&self) {
        self.tidy_at(Instant::now());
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

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        let number = u32::try_from(shard.id).ok()?;
        Some(self.role.held(&shard.index.uuid, number))
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        if !self.assigned(&request.index, request.shard) {
            return Err(refuse::not_held_named(&request.index, request.shard));
        }
        self.bulk.apply_bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        // A replica holds no writer, and a realtime get is the primary's:
        // the coordinator tries the next copy.
        if !self.assigned(&request.index, request.shard) {
            return Err(refuse::not_held_named(&request.index, request.shard));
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
        // a refresh interval; the writer's own member takes each commit.
        if !self.role.held(&ask.shard.index.uuid, shard) {
            let every = refresh_every(&self.catalog, &ask.shard.index.uuid);
            if let Some(every) = every {
                self.searcher
                    .freshen((index, &ask.shard.index.uuid), shard, every);
            }
        }
        self.searcher.search(index, shard, ask)
    }
}

#[cfg(test)]
#[path = "writers_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "writers_refresh_tests.rs"]
mod refresh_tests;

#[cfg(test)]
#[path = "writers_restart_tests.rs"]
mod restart_tests;
