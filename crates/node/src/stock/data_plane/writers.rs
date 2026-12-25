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

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_cluster::LeaseClock;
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
use super::plan::Assigned;
use super::projection::Projection;
use crate::assemble_writer::{Writer, role};
use crate::boot::support::{INCARNATION_WINDOW, READ_BUFFER, REPLAY_BUFFER};
use crate::bulk_handler::BulkHandler;
use crate::descriptor_routes::DescriptorRoutes;
use crate::read_forward::GetHandler;
use crate::writer::{
    Closed, DescriptorIncarnation, HeadOpener, PublishTimer, ShardOpener, Takeover, WriterRole,
};

/// Why a search on a copy held here is refused.
pub(crate) const NO_SEARCH: &str = "search on a Rust node's hybrid or ebs shard copy is not \
     served yet";

/// The member's writers: one role for every primary held here.
pub(crate) struct Writers {
    role: Arc<WriterRole>,
    catalog: Catalog,
    projection: Arc<Projection>,
    bulk: BulkHandler,
    get: GetHandler,
    /// Shards whose close kept them held, as (index UUID, shard): closed
    /// again on each tidy until given back.
    closing: Mutex<BTreeSet<(String, u32)>>,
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
        let publish = PublishTimer::spawn(Arc::clone(&role), node.publish_every);
        let records: Arc<dyn BlobStore> = Arc::clone(store);
        Ok(Self {
            bulk: BulkHandler::new(Arc::clone(&role), routes, &config.node_id),
            get: GetHandler::new(Arc::clone(&role), &config.node_id),
            role,
            catalog: Catalog::new(Arc::new(BucketRecords::new(records, &config.base))),
            projection: Arc::clone(&bucket.projection),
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

    /// Holds `assigned`'s shard as its writer.
    fn hold(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        let info = self.index(state, assigned)?;
        let shard = shard_number(&assigned.shard)?;
        self.closing().remove(&(info.uuid.clone(), shard));
        self.role.hold(&info, shard).map_err(|e| e.to_string())
    }

    fn closing(&self) -> std::sync::MutexGuard<'_, BTreeSet<(String, u32)>> {
        self.closing.lock().unwrap_or_else(PoisonError::into_inner)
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
}

/// The shard number of `shard`.
fn shard_number(shard: &ShardId) -> Result<u32, String> {
    u32::try_from(shard.id).map_err(|_| format!("shard number {} is negative", shard.id))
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
        if !self.close_one(uuid, number) {
            // ALLOC: one entry a shard whose close is owed.
            self.closing().insert((uuid.to_owned(), number));
        }
    }

    fn tidy(&self) {
        // ALLOC: the closes owed, few and short-lived.
        let owed: Vec<(String, u32)> = self.closing().iter().cloned().collect();
        for (uuid, shard) in owed {
            if self.close_one(&uuid, shard) {
                self.closing().remove(&(uuid, shard));
            }
        }
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.bulk.apply_bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.get.answer(request.clone())
    }

    fn search(&self, _: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        Err(refuse::illegal_state(NO_SEARCH.to_owned()))
    }
}

#[cfg(test)]
#[path = "writers_tests.rs"]
mod tests;
