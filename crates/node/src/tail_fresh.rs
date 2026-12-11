//! Whether a reader may answer for a shard: only while it knows it holds
//! every write its writer answered as refreshed.
//!
//! Ported from `ensureFresh` of the shell's `TailOverlays`
//! (`serverless/shell/src/main/java/org/opensearch/serverless/transport/TailOverlays.java`)
//! in its `everywhere` visibility mode. Under a grant from the writer the
//! reader holds every such write; without one it asks the writer, once for
//! every search that finds none meanwhile, and one that still cannot know
//! refuses, so the search asks the next copy. Blocking: the ask is a round
//! trip.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_transport::actions::tail::{CHECK, FetchRequest, FetchResponse, ShardRef};
use oss_transport::stream::TaskId;

use crate::overlay_builder::TailFetcher;
use crate::tail_held::TailHeld;
use crate::tail_reader_link::Clock;

type Key = (String, u32);

/// Whether a shard's head is released: index name and shard.
pub type Unowned = Arc<dyn Fn(&str, u32) -> bool + Send + Sync>;

/// The node a shard's head names as its owner, if any: index name and shard.
pub type Owner = Arc<dyn Fn(&str, u32) -> Option<String> + Send + Sync>;

/// How long an owner read is kept: short, because it exists to find a node
/// that has just taken the shard.
const OWNER_KEEP_MILLIS: i64 = 250;

/// How long a verdict that a shard is unowned, or not, is kept.
const UNOWNED_KEEP_MILLIS: i64 = 2_000;

/// The most verdicts kept; a full cache is cleared.
const UNOWNED_KEPT: usize = 4_096;

/// Decides whether a shard held here may answer a search.
pub struct TailFresh {
    held: Arc<TailHeld>,
    fetcher: Arc<dyn TailFetcher>,
    subscriber: String,
    clock: Clock,
    /// Whether grants are in force (`everywhere`); off, every search may
    /// answer.
    grants: AtomicBool,
    /// Whether a search has the engine take what is held for it before it
    /// answers without a grant (`serving`): the writer waited for these
    /// records to be taken, so they must be searchable.
    applies: AtomicBool,
    /// Held while the writer is asked for a grant, so searches that find
    /// none ask once between them.
    asking: Mutex<HashMap<Key, Arc<Mutex<()>>>>,
    /// Reads whether a shard's head is released, when wired.
    unowned: Option<Unowned>,
    /// The verdicts of `unowned`, with when each was read.
    verdicts: Mutex<HashMap<Key, (i64, bool)>>,
    /// Reads which node a shard's head names, when wired.
    owner: Option<Owner>,
    /// The reads of `owner`, with when each was made.
    owners: Mutex<HashMap<Key, (i64, Option<String>)>>,
    checks: AtomicU64,
    refusals: AtomicU64,
    unreachable: AtomicU64,
}

impl TailFresh {
    /// A check over `held`, asking writers through `fetcher` as `subscriber`.
    pub fn new(
        held: Arc<TailHeld>,
        fetcher: Arc<dyn TailFetcher>,
        subscriber: String,
        clock: Clock,
        grants: bool,
    ) -> Self {
        Self {
            held,
            fetcher,
            subscriber,
            clock,
            grants: AtomicBool::new(grants),
            applies: AtomicBool::new(false),
            asking: Mutex::new(HashMap::new()),
            unowned: None,
            verdicts: Mutex::new(HashMap::new()),
            owner: None,
            owners: Mutex::new(HashMap::new()),
            checks: AtomicU64::new(0),
            refusals: AtomicU64::new(0),
            unreachable: AtomicU64::new(0),
        }
    }

    /// This check with a search taking what is held for it first even where
    /// no grant is asked.
    #[must_use]
    pub fn applying(self, applies: bool) -> Self {
        self.applies.store(applies, Ordering::Relaxed);
        self
    }

    /// This check with `unowned` to read whether a shard's head is
    /// released: a writer that no longer holds a shard (it let the shard go
    /// after publishing everything and gave its head back) says only that
    /// the shard is not its to answer for, and with no owner the commit is
    /// all there is.
    #[must_use]
    pub fn with_unowned(mut self, unowned: Unowned) -> Self {
        self.unowned = Some(unowned);
        self
    }

    /// This check with `owner` to read which node holds a shard now: the
    /// writer that staged the commit a reader holds may have handed the
    /// shard on, and then only its current owner can say how far the writes
    /// it answered as refreshed went.
    #[must_use]
    pub fn with_owner(mut self, owner: Owner) -> Self {
        self.owner = Some(owner);
        self
    }

    /// The node the shard's head names, as last read within
    /// `OWNER_KEEP_MILLIS`.
    fn current_owner(&self, index: &str, uuid: &str, shard: u32) -> Option<String> {
        let read = self.owner.as_ref()?;
        let now = (self.clock)();
        if let Some((at, owner)) = self
            .owners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(uuid.to_owned(), shard))
            && now.saturating_sub(*at) < OWNER_KEEP_MILLIS
        {
            return owner.clone();
        }
        // Read with no lock held: the heads of other shards are read at once.
        let owner = read(index, shard);
        let mut owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        if owners.len() >= UNOWNED_KEPT {
            owners.clear();
        }
        // ALLOC: one key a shard read, at most UNOWNED_KEPT.
        owners.insert((uuid.to_owned(), shard), (now, owner.clone()));
        owner
    }

    /// Whether the shard's head is released, as last read within
    /// `UNOWNED_KEEP_MILLIS`.
    fn is_unowned(&self, index: &str, uuid: &str, shard: u32) -> bool {
        let Some(read) = &self.unowned else {
            return false;
        };
        let now = (self.clock)();
        if let Some((at, unowned)) = self
            .verdicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(uuid.to_owned(), shard))
            && now.saturating_sub(*at) < UNOWNED_KEEP_MILLIS
        {
            return *unowned;
        }
        // Read with no lock held: the heads of other shards are read at once.
        let unowned = read(index, shard);
        let mut verdicts = self.verdicts.lock().unwrap_or_else(PoisonError::into_inner);
        if verdicts.len() >= UNOWNED_KEPT {
            verdicts.clear();
        }
        // ALLOC: one key a shard read, at most UNOWNED_KEPT.
        verdicts.insert((uuid.to_owned(), shard), (now, unowned));
        unowned
    }

    /// Changes the mode a running check is in: whether grants are in force
    /// and whether a search takes what is held for it first. Searches that
    /// began judge by the mode they found.
    pub fn set_mode(&self, grants: bool, applies: bool) {
        self.grants.store(grants, Ordering::Relaxed);
        self.applies.store(applies, Ordering::Relaxed);
    }

    /// The mode in force: grants, then applies.
    pub fn mode(&self) -> (bool, bool) {
        (
            self.grants.load(Ordering::Relaxed),
            self.applies.load(Ordering::Relaxed),
        )
    }

    /// Serialized grant asks (excluding supplemental CHECKs), searches
    /// refused for want of a grant, and writers that did not answer.
    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.checks.load(Ordering::Relaxed),
            self.refusals.load(Ordering::Relaxed),
            self.unreachable.load(Ordering::Relaxed),
        )
    }

    /// Whether the tail this node holds from `writer` covers every write the
    /// writer acknowledged.
    pub fn holds_tail(&self, uuid: &str, shard: u32, writer: &str) -> bool {
        self.held.holds(uuid, shard, writer)
    }

    fn granted(&self, uuid: &str, shard: u32, writer: &str) -> bool {
        self.held.granted(uuid, shard, writer, (self.clock)())
    }

    fn ask(
        &self,
        index: &str,
        uuid: &str,
        shard: u32,
        writer: &str,
        commit_checkpoint: i64,
        subscription: i64,
    ) -> Option<FetchResponse> {
        // ALLOC: one request a grant ask, a few short strings.
        let request = FetchRequest {
            parent: TaskId::EMPTY,
            shard: ShardRef {
                index_name: index.to_owned(),
                index_uuid: uuid.to_owned(),
                shard: i32::try_from(shard).unwrap_or(i32::MAX),
            },
            after_seq_no: commit_checkpoint,
            subscriber: self.subscriber.clone(),
            subscription,
        };
        // The search waits on this call, on its own thread: it is the search's
        // leg to the writer.
        let _leg = oss_blob::cost::peer_call(writer);
        self.fetcher.fetch(writer, &request)
    }

    /// Whether shard `shard` of `uuid`, open on a commit at
    /// `commit_checkpoint`, may answer a search that started before this
    /// call: whether it holds every write `writer` may have answered as
    /// refreshed. `apply_pending` has the engine take what is held for it, so
    /// a record it cannot take is known.
    ///
    /// Under a grant from the writer it may. Without one it asks the writer
    /// for a renewal of the subscription it holds, or a subscription anew
    /// with what is kept past its commit. One that still holds no grant (no
    /// overlay, a gap, a record its engine left out) may answer only if its
    /// commit holds every write the writer says it may have answered as
    /// refreshed. A writer that does not answer is treated as dead: the
    /// reader serves its commit, as it does for any acknowledged write until
    /// the shard is taken over.
    pub fn ensure_fresh(
        &self,
        index: &str,
        uuid: &str,
        shard: u32,
        writer: &str,
        commit_checkpoint: i64,
        apply_pending: &dyn Fn(),
    ) -> bool {
        self.ensure_required(
            index,
            uuid,
            shard,
            writer,
            commit_checkpoint,
            apply_pending,
            &Cell::new(i64::MIN),
        )
    }

    /// The same check, retaining finite claims across one search's reopens.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_required(
        &self,
        index: &str,
        uuid: &str,
        shard: u32,
        writer: &str,
        commit_checkpoint: i64,
        apply_pending: &dyn Fn(),
        required: &Cell<i64>,
    ) -> bool {
        self.ensure_from(
            index,
            uuid,
            shard,
            writer,
            commit_checkpoint,
            apply_pending,
            Asking::Stager,
            required,
        )
    }

    /// [`Self::ensure_fresh`], asking `writer` as `asking` says: the writer
    /// that staged the commit may be replaced by the node the head names, and
    /// that node, asked because the writer handed the shard on, is not taken
    /// as dead when it does not answer.
    #[allow(clippy::too_many_arguments)]
    fn ensure_from(
        &self,
        index: &str,
        uuid: &str,
        shard: u32,
        writer: &str,
        commit_checkpoint: i64,
        apply_pending: &dyn Fn(),
        asking: Asking,
        required: &Cell<i64>,
    ) -> bool {
        let may_redirect = asking == Asking::Stager;
        let (grants, applies) = self.mode();
        if !grants {
            if applies {
                apply_pending();
            }
            if commit_checkpoint < required.get() {
                self.refusals.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            return true;
        }
        if commit_checkpoint >= required.get() && self.granted(uuid, shard, writer) {
            apply_pending();
            if self.granted(uuid, shard, writer) {
                return true;
            }
        }
        let mut claimed_through = i64::MAX;
        let mut asked = false;
        let mut subscribed = false;
        let mut unanswered = false;
        let gate = Arc::clone(
            self.asking
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry((uuid.to_owned(), shard))
                .or_default(),
        );
        {
            let _asking = gate.lock().unwrap_or_else(PoisonError::into_inner);
            if commit_checkpoint < required.get() || !self.granted(uuid, shard, writer) {
                let subscription = self.held.subscription_to_ask(uuid, shard, writer);
                self.checks.fetch_add(1, Ordering::Relaxed);
                let sent_at = (self.clock)();
                if let Some(answer) =
                    self.ask(index, uuid, shard, writer, commit_checkpoint, subscription)
                {
                    asked = true;
                    claimed_through = answer.claimed_through;
                    if claimed_through != i64::MAX {
                        required.set(required.get().max(claimed_through));
                    }
                    if subscription != CHECK {
                        subscribed = true;
                        self.held
                            .answered(uuid, shard, writer, subscription, sent_at, &answer);
                    }
                } else {
                    unanswered = true;
                }
            }
        }
        apply_pending();
        // The grant this search just asked for held every write acknowledged
        // when it was sent, which is every write this search must see: a slow
        // ask or build that outlasts the grant's own span does not undo it.
        if (self.granted(uuid, shard, writer)
            || (subscribed && self.held.holds(uuid, shard, writer)))
            && (commit_checkpoint >= required.get()
                || (claimed_through != i64::MAX && claimed_through >= required.get()))
        {
            return true;
        }
        // The writer that staged this commit is gone, and the head may name
        // the node that took the shard: its writes are acknowledged by that
        // node, which is the one to ask (and to subscribe to).
        if unanswered
            && may_redirect
            && let Some(owner) = self.current_owner(index, uuid, shard)
            && owner != writer
        {
            return self.ensure_from(
                index,
                uuid,
                shard,
                &owner,
                commit_checkpoint,
                apply_pending,
                Asking::DeadStagersOwner,
                required,
            );
        }
        // The node a live writer handed the shard to did not answer: the
        // writes it acknowledged are not known, and the old writer's last
        // commit may be newer than this one, so the search is refused.
        let refuse = |this: &Self| {
            this.refusals.fetch_add(1, Ordering::Relaxed);
            false
        };
        if unanswered && asking == Asking::HandedOwner {
            return refuse(self);
        }
        if unanswered {
            if commit_checkpoint < required.get() {
                return refuse(self);
            }
            // The writer did not answer, or this node's leases show it gone:
            // treated as dead for the whole search. Asking again for how far
            // its writes went could find it alive a moment later (a lease
            // view that was stale and has since been refreshed) and refuse a
            // search that the first answer let through.
            self.unreachable.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if !asked {
            let Some(answer) = self.ask(index, uuid, shard, writer, commit_checkpoint, CHECK)
            else {
                if asking == Asking::HandedOwner {
                    return refuse(self);
                }
                if commit_checkpoint < required.get() {
                    return refuse(self);
                }
                self.unreachable.fetch_add(1, Ordering::Relaxed);
                return true;
            };
            claimed_through = answer.claimed_through;
            if claimed_through != i64::MAX {
                required.set(required.get().max(claimed_through));
            }
        }
        if commit_checkpoint >= claimed_through && commit_checkpoint >= required.get() {
            return true;
        }
        // "Not this node's to say" while the head names another node: the
        // writer that staged this commit handed the shard on, and the node
        // that holds it now acknowledges the writes above it. A warm move
        // publishes nothing on the way, so the commit stays open on readers
        // until that node's next publish: they subscribe to it, as to the
        // taker of a dead writer's shard, and hold its tail meanwhile.
        if claimed_through == i64::MAX
            && may_redirect
            && let Some(owner) = self.current_owner(index, uuid, shard)
            && owner != writer
        {
            return self.ensure_from(
                index,
                uuid,
                shard,
                &owner,
                commit_checkpoint,
                apply_pending,
                Asking::HandedOwner,
                required,
            );
        }
        // "Not this node's to say" with no node whose it is: the writer let
        // the shard go and its head is released, so nothing newer than the
        // commit was answered as refreshed.
        if claimed_through == i64::MAX
            && commit_checkpoint >= required.get()
            && self.is_unowned(index, uuid, shard)
        {
            return true;
        }
        refuse(self)
    }
}

/// Which node a freshness check asks, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asking {
    /// The writer that staged the open commit.
    Stager,
    /// The node the head names, the stager not answering.
    DeadStagersOwner,
    /// The node the head names, the stager saying it handed the shard on.
    HandedOwner,
}

#[cfg(test)]
#[path = "tail_fresh_observed_tests.rs"]
mod observed_tests;
