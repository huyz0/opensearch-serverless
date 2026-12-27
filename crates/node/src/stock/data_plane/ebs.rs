//! What a member serving `ebs` runs beside its writers (spec
//! `docs/specs/stock-ebs`, E6), as a serverless node in ebs mode runs it,
//! built from boot's own builders over the member's [`Bucket`]: the quorum
//! write log's writer, which acknowledges a write once the writer and one
//! peer in another zone keep it, and the takeover's reader of a departed
//! writer's quorum log; the copy gates, which publish a commit only once
//! holders in two zones keep its files; the holder, which copies and keeps
//! other writers' commits on this member's disk under its holdings record;
//! peer reads of those copies; the collection of what no shard needs any
//! more; and the look at shards let go of whose log runs wait.
//!
//! Not run yet, each named in the spec: the repair of copies a lost holder
//! kept, the dead-log pass, the drain, the shed of a full disk, the scrub,
//! and the route that closes a gone writer's epochs by hand.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use oss_blob::BlobStore;
use oss_cluster::holdings::Holdings;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::client::Client;
use oss_types::settings::Live;
use oss_writer::log::NodeLogCommitter;
use oss_writer::takeover::Predecessors;

use super::bucket::Bucket;
use super::signed::Signed;
use crate::boot::copy_confirm::ebs_drain::{deleted_check, release_deleted};
use crate::boot::copy_confirm::quorum_writer::{self, WriterParts};
use crate::boot::copy_confirm::{gc_tick, peer_reads, reconciled, released};
use crate::boot::push_wiring::wire_copy_gates;
use crate::boot::renew::Renewal;
use crate::copy_confirm::{Activity, ConfirmHandler, GroupRecord, Holder, HolderState};
use crate::lifecycle::Readiness;
use crate::local_copy::LocalCopies;
use crate::writer::WriterRole;

/// What runs for a member's `ebs` shards while its writers do.
pub(crate) struct Ebs {
    /// The quorum log's committer, for the replica's upkeep.
    pub(crate) committer: Arc<NodeLogCommitter>,
    /// The takeover's readers, the quorum log's among them: what departed
    /// members' quorum logs are read through.
    pub(crate) predecessors: Arc<Predecessors>,
    /// The writer role the quorum log was installed on.
    pub(crate) role: Arc<WriterRole>,
    /// The local copies: commits of shards on node disks are read through
    /// them.
    pub(crate) copies: Arc<LocalCopies>,
    /// Set when the writers stop: a holdings reconcile still running fills
    /// no slot and lets nothing go after.
    stopped: Arc<AtomicBool>,
    /// The released look's and the GC's threads, stopped with the writers.
    _threads: Vec<Renewal>,
}

/// The writers' side an [`Ebs`] is wired into: the role, the local copies
/// the reader reads through, and the memory the role reserves from.
pub(crate) type Writing<'a> = (
    &'a Arc<WriterRole>,
    &'a Arc<LocalCopies>,
    &'a oss_mem::MemoryBudget,
);

impl Ebs {
    /// Wires the quorum log, copy gates, holder, peer reads and GC of a
    /// member whose configuration writes the quorum log into `writing`,
    /// the takeover reading departed writers' quorum logs through
    /// `predecessors`, calls signed by `signed` over `client`; `None` for a
    /// member that does not, which wires nothing and reads nothing.
    ///
    /// # Errors
    ///
    /// The quorum log committer or the takeover's reader already set, the
    /// holdings record not claimed, or a thread not started.
    pub(crate) fn wire(
        bucket: &Bucket,
        (role, copies, budget): Writing<'_>,
        predecessors: Arc<Predecessors>,
        (signed, client): (&Signed, &Arc<Client>),
    ) -> Result<Option<Self>, String> {
        let config = &bucket.config;
        let heads = (&bucket.heads, &bucket.names, bucket.ephemeral.as_str());
        let Some(parts) = WriterParts::of(config, &bucket.log, heads) else {
            return Ok(None);
        };
        let text = |e: crate::boot::BootError| e.to_string();
        // A member reads no serverless cluster setting: every one at its
        // default (E2).
        let live = Arc::new(Live::new());
        let state = bucket.registers.shard_state(&bucket.store);
        let membership = &bucket.membership;
        let auth = &signed.auth;
        wire_copy_gates(role, (client, auth), membership, config);
        let committer = quorum_writer::install(
            parts.reading(Arc::clone(&predecessors)),
            &signed.replica,
            (role, budget),
            config,
            (membership, &bucket.clock),
            (client, auth, &live),
            (&state, None),
        )
        .map_err(text)?;
        let mut threads = Vec::with_capacity(2);
        threads.extend(
            released::wire(role, config, (&bucket.registers, &bucket.store)).map_err(text)?,
        );
        peer_reads::install_on(
            (copies, role, &signed.reads),
            (config, signed.serve.as_ref()),
            (membership, &bucket.clock),
            (client, auth, Arc::clone(&live)),
        );
        let gc: Arc<OnceLock<Arc<crate::node_gc::Watch>>> = Arc::default();
        threads.push(
            gc_tick::start(&gc, &live, &bucket.readiness)
                .map_err(|e| format!("the ebs gc thread: {e}"))?,
        );
        let stopped = Arc::new(AtomicBool::new(false));
        hold(bucket, (role, copies), (signed, &gc), &stopped)?;
        Ok(Some(Self {
            committer,
            predecessors,
            role: Arc::clone(role),
            copies: Arc::clone(copies),
            stopped,
            _threads: threads,
        }))
    }
}

impl Drop for Ebs {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

/// What a member's holder asks of it: a member never drains, and its
/// lease must be self-valid by its own clock.
struct MemberState {
    membership: Arc<Membership>,
    readiness: Arc<Readiness>,
    clock: Arc<dyn LeaseClock>,
}

impl HolderState for MemberState {
    fn draining(&self) -> bool {
        self.readiness.state() == "draining"
    }

    fn self_valid(&self) -> bool {
        self.membership.own_expires_at_millis() != 0
            && self.membership.self_valid_at(self.clock.now_millis())
    }
}

/// Claims the member's holdings record (one register write a start), then,
/// off the start, reconciles it with what the local copies hold and starts
/// confirming: the holder answers `signed`'s confirmations, keeps the
/// writer's own copies, and the GC in `gc` collects what no shard needs.
fn hold(
    bucket: &Bucket,
    (role, copies): (&Arc<WriterRole>, &Arc<LocalCopies>),
    (signed, gc): (&Signed, &Arc<OnceLock<Arc<crate::node_gc::Watch>>>),
    stopped: &Arc<AtomicBool>,
) -> Result<(), String> {
    let config = &bucket.config;
    let store: &Arc<dyn BlobStore> = &bucket.store;
    let holdings = Holdings::claim(
        bucket.registers.shard_state(store),
        &config.base,
        &config.node_id,
        &bucket.ephemeral,
    )
    .map_err(|e| format!("the holdings record: {e}"))?;
    let deleted = deleted_check(config, (&bucket.registers, store))?;
    let stripes = bucket
        .registers
        .stripes(Arc::clone(store), &config.base)
        .map_err(|e| format!("the gc's change stripes: {e}"))?;
    let looks = deleted_check(config, (&bucket.registers, store))?;
    let state = MemberState {
        membership: Arc::clone(&bucket.membership),
        readiness: Arc::clone(&bucket.readiness),
        clock: Arc::clone(&bucket.clock),
    };
    let (slot, copies, gc) = (
        Arc::clone(&signed.confirm),
        Arc::clone(copies),
        Arc::clone(gc),
    );
    let own_gates = role.copy_gates();
    let stopped = Arc::clone(stopped);
    std::thread::Builder::new()
        .name("holdings-reconcile".to_owned())
        .spawn(move || {
            let held: Vec<String> = copies
                .held_shards()
                .into_iter()
                .map(|(shard, index)| oss_format::holding_line(&shard, index.as_deref()))
                // ALLOC: one record line a held shard, once at start.
                .collect();
            // No repair runs on a member yet: a shard recorded and no
            // longer held is dropped from the record, not kept for one.
            let Some(holdings) = reconciled(holdings, &held, &mut |_| false) else {
                oss_obs::error!(
                    "stock member: another process owns this member's holdings record; it \
                     confirms no copy and opens no ebs primary until it restarts"
                );
                return;
            };
            if stopped.load(Ordering::Acquire) {
                return;
            }
            let holdings = Arc::new(holdings);
            let holder = Arc::new(Holder::new(
                Arc::clone(&copies) as Arc<dyn crate::copy_confirm::CopyFiles>,
                Arc::new(GroupRecord::new(Arc::clone(&holdings))),
                Arc::new(state),
                Arc::new(Activity::default()),
            ));
            let looked = std::time::Instant::now();
            // The writer keeps its own copies of its ebs shards through
            // its holder: until now, they publish nothing.
            if let Some(gates) = &own_gates {
                gates.set_on_disks_store(Arc::new(copies.local_only()));
                gates.set_own_keep(Arc::clone(&holder) as Arc<dyn crate::copy_gate::OwnKeep>);
            }
            slot.set(Arc::new(ConfirmHandler::new(Some(holder)))).ok();
            let watch = Arc::new(crate::node_gc::Watch::new(
                Box::new(stripes),
                Box::new(looks),
                Arc::clone(&copies) as Arc<dyn crate::node_gc::Held>,
                Arc::clone(&holdings) as Arc<dyn crate::node_gc::Record>,
            ));
            // The marks first: a delete after the look-up began is seen at
            // the first pass.
            watch.mark();
            release_deleted(&deleted, &copies, &holdings, looked);
            gc.set(watch).ok();
        })
        .map_err(|e| format!("the holdings reconcile thread: {e}"))?;
    Ok(())
}
