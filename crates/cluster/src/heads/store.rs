//! Reading and taking a shard's head.

use std::sync::Arc;

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{MAX_SHARD_HEAD_BYTES, ShardHead};

use super::bucket::{BucketHeads, Turns};
use super::shard_head_key;
use crate::error::ClusterError;
use crate::lease::{LeaseClock, LivenessOracle};

/// A head read to be handed over: its key, the generation read and the
/// head as read. Made by [`ShardHeadStore::transfer_read`].
#[derive(Debug, Clone)]
pub struct TransferRead {
    key: String,
    generation: u64,
    head: ShardHead,
}

/// What a take came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acquisition {
    /// This process owns the shard now.
    Won {
        /// The head as written.
        head: ShardHead,
        /// The node the shard was taken from, if another owned it.
        taken_from: Option<String>,
    },
    /// Another owner is live, or won the race: its head.
    HeldByAnother(ShardHead),
}

/// Which takes a caller declines: those naming a writer, or not.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Clean {
    /// Every take answers.
    No,
    /// A take that would name a writer is declined.
    Yes,
    /// As `Yes`, except this process's own head when it logged nothing.
    OwnLogEmpty,
}

/// A deployment's shard heads.
pub struct ShardHeadStore {
    /// The head registers: by default the object store's own.
    pub(super) state: Arc<dyn StateStore>,
    pub(super) base: String,
    pub(super) clock: Arc<dyn LeaseClock>,
    pub(super) lease_ttl_millis: i64,
    pub(super) oracle: Arc<LivenessOracle>,
    pub(super) buckets: Option<Arc<dyn BucketHeads>>,
    pub(super) turns: Turns,
}

impl ShardHeadStore {
    /// The heads under `base`, an acquisition stamping its claim
    /// `lease_ttl_millis` ahead, judging an owner's liveness by `oracle`.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Format`] for a base that is not empty and does not
    /// end in `/`.
    pub fn new(
        store: Arc<dyn BlobStore>,
        base: &str,
        clock: Arc<dyn LeaseClock>,
        lease_ttl_millis: i64,
        oracle: Arc<LivenessOracle>,
    ) -> Result<Self, ClusterError> {
        // The same check every register key makes.
        oss_format::cluster_config_key(base)?;
        Ok(Self {
            // ALLOC: one adapter, once a store.
            state: Arc::new(BlobState::new(store)),
            // ALLOC: the base, once a store.
            base: base.to_owned(),
            clock,
            lease_ttl_millis,
            oracle,
            buckets: None,
            // ALLOC: empty until a bucket is taken.
            turns: Turns::default(),
        })
    }

    /// These heads in `state` instead of the object store's registers.
    /// Every node of a deployment must use the same: two stores would let
    /// two owners hold one shard. Readers of these keys elsewhere still
    /// read the object store (docs/specs/metadata-on-state), so a node
    /// wires this only with them.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.state = state;
        self
    }

    pub(super) fn read_raw(&self, key: &str) -> Result<Option<(u64, ShardHead)>, ClusterError> {
        // ALLOC: one head's bytes a read, at most MAX_SHARD_HEAD_BYTES.
        let mut buf = vec![0u8; MAX_SHARD_HEAD_BYTES];
        let Some(read) = self.state.read(key, &mut buf)? else {
            return Ok(None);
        };
        let head = ShardHead::parse(buf.get(..read.len).unwrap_or_default())?;
        Ok(Some((read.generation, head)))
    }

    /// The head of shard `shard` of `index`, or `None` if the shard was
    /// never activated: one GET.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn read(&self, index: &str, shard: u32) -> Result<Option<ShardHead>, ClusterError> {
        if let Some(member) = self.member_of(index, shard, None)? {
            return self.read_member(&member, index, shard);
        }
        let key = shard_head_key(&self.base, index, shard);
        Ok(self.read_raw(&key)?.map(|(_, head)| head))
    }

    /// Tries to take the shard for this process, bumping its term.
    ///
    /// An absent head is created at term 1. An unowned head, one whose
    /// owner is not live, and one left by another incarnation of the index
    /// (same name, other uuid) are taken at the next term, naming the
    /// previous owner among the writers whose logs the new owner reads. A
    /// live owner refuses, and so does a lost race, with the winner's head.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn acquire(
        &self,
        index: &str,
        shard: u32,
        node_id: &str,
        ephemeral_id: &str,
        index_uuid: Option<&str>,
    ) -> Result<Acquisition, ClusterError> {
        // Without `clean` every take answers: none is declined.
        self.acquire_with(index, shard, (node_id, ephemeral_id), index_uuid, Clean::No)?
            .ok_or(ClusterError::Contended)
    }

    /// As [`Self::acquire`], but `None`, with nothing revoked or written,
    /// where the take would leave the head naming a writer: the head names
    /// writers already, or an owner whose node lease is not live, or this
    /// node. For
    /// a shard whose earlier writers' logs this node cannot replay. A live
    /// other owner still answers [`Acquisition::HeldByAnother`]. A bucket
    /// member's head is taken as [`Self::acquire`] takes it. With
    /// `own_clean` (this process logged nothing of the shard that is not
    /// published), a head this very process owns and that names no writer
    /// is taken at the next term without naming it.
    ///
    /// # Errors
    ///
    /// As [`Self::acquire`].
    pub fn acquire_unnamed(
        &self,
        index: &str,
        shard: u32,
        (node_id, ephemeral_id): (&str, &str),
        index_uuid: Option<&str>,
        own_clean: bool,
    ) -> Result<Option<Acquisition>, ClusterError> {
        let clean = if own_clean {
            Clean::OwnLogEmpty
        } else {
            Clean::Yes
        };
        self.acquire_with(index, shard, (node_id, ephemeral_id), index_uuid, clean)
    }

    fn acquire_with(
        &self,
        index: &str,
        shard: u32,
        (node_id, ephemeral_id): (&str, &str),
        index_uuid: Option<&str>,
        clean: Clean,
    ) -> Result<Option<Acquisition>, ClusterError> {
        if let Some(member) = self.member_of(index, shard, index_uuid)? {
            return self
                .acquire_member(&member, index, shard, node_id, ephemeral_id)
                .map(Some);
        }
        let first = self.acquire_once(index, shard, node_id, ephemeral_id, index_uuid, clean)?;
        // A race lost to a release leaves the head unowned, and a take that
        // finds an unowned head wins it: once more is enough, since a release
        // is made once a sleep.
        match first {
            Some(Acquisition::HeldByAnother(ref head)) if head.owner_node_id.is_none() => {
                self.acquire_once(index, shard, node_id, ephemeral_id, index_uuid, clean)
            }
            other => Ok(other),
        }
    }

    /// Whether the head's owner may be taken from at `now`: its lease is
    /// revoked or superseded (a verdict, an early revoke, a restart), or the
    /// claim has run out and its lease is dead by the clock, which is revoked
    /// first. A claim that stands is a floor only while the lease stands.
    pub(super) fn owner_gone(&self, owner: &str, head: &ShardHead, now: i64) -> bool {
        let ephemeral = head.owner_ephemeral_id.as_deref();
        if head.is_held_at(now) {
            self.oracle.is_revoked(owner, ephemeral)
        } else {
            self.oracle.revoke(owner, ephemeral)
        }
    }

    fn acquire_once(
        &self,
        index: &str,
        shard: u32,
        node_id: &str,
        ephemeral_id: &str,
        index_uuid: Option<&str>,
        clean: Clean,
    ) -> Result<Option<Acquisition>, ClusterError> {
        let key = shard_head_key(&self.base, index, shard);
        let now = self.clock.now_millis();
        let claim = now.saturating_add(self.lease_ttl_millis);
        let owned = |term: i64| ShardHead {
            // ALLOC: one head a take.
            index: index.to_owned(),
            shard,
            term,
            // ALLOC: the ids of one head a take.
            owner_node_id: Some(node_id.to_owned()),
            // ALLOC: as above.
            owner_ephemeral_id: Some(ephemeral_id.to_owned()),
            lease_expires_at_millis: claim,
            // ALLOC: as above.
            index_uuid: index_uuid.map(str::to_owned),
            // ALLOC: none until a writer is named.
            writers: Vec::new(),
            sealed: false,
        };
        let Some((generation, current)) = self.read_raw(&key)? else {
            let head = owned(1);
            return match self.state.create(&key, &head.to_bytes()?)? {
                SwapOutcome::Applied(_) => Ok(Some(Acquisition::Won {
                    head,
                    taken_from: None,
                })),
                SwapOutcome::Conflict(_) => self.winner(&key).map(Some),
            };
        };
        let other_incarnation = match (index_uuid, current.index_uuid.as_deref()) {
            (Some(ours), Some(theirs)) => ours != theirs,
            _ => false,
        };
        // This process's own head, nothing of it logged: taken unnamed.
        let own_unnamed = clean == Clean::OwnLogEmpty
            && current.owner_node_id.as_deref() == Some(node_id)
            && current.owner_ephemeral_id.as_deref() == Some(ephemeral_id)
            && current.writers.is_empty();
        if clean != Clean::No && !other_incarnation && !own_unnamed {
            // A live other owner keeps the shard, whether or not its claim
            // in the head lapsed: liveness is its node lease, read once and
            // never revoked here. An owner whose lease somebody revoked
            // keeps nothing: declined here, the named take replays its log.
            if let Some(owner) = current.owner_node_id.as_deref()
                && owner != node_id
                && (current.is_held_at(now)
                    || self
                        .oracle
                        .is_live(owner, current.owner_ephemeral_id.as_deref()))
                && !self
                    .oracle
                    .is_revoked(owner, current.owner_ephemeral_id.as_deref())
            {
                return Ok(Some(Acquisition::HeldByAnother(current)));
            }
            if !current.writers.is_empty() || current.owner_node_id.is_some() {
                return Ok(None);
            }
        }
        // A dead owner's lease is revoked before its shard is taken, so a
        // clock beyond the skew budget cannot leave it serving on. Not for
        // another incarnation, nor for this node's own id. The owner's claim
        // is a floor only while its lease stands: a lease already revoked
        // (a peers' verdict, an early revoke, a release) frees the shard
        // now, and costs one lease read to find out. The owner is fenced by
        // the head and the log, never by this claim.
        if !other_incarnation
            && let Some(owner) = current.owner_node_id.as_deref()
            && owner != node_id
            && !self.owner_gone(owner, &current, now)
        {
            return Ok(Some(Acquisition::HeldByAnother(current)));
        }
        let taken_from = if other_incarnation {
            None
        } else {
            current.owner_node_id.clone()
        };
        let mut next = owned(current.term.saturating_add(1));
        if !other_incarnation {
            // A seal outlives every take of its incarnation.
            next.sealed = current.sealed;
        }
        if !other_incarnation && !own_unnamed {
            next.writers = current.writers.clone();
            next = next.with_writer(current.owner_node_id.as_deref());
        }
        match self.state.swap(&key, generation, &next.to_bytes()?)? {
            SwapOutcome::Applied(_) => Ok(Some(Acquisition::Won {
                head: next,
                taken_from,
            })),
            SwapOutcome::Conflict(_) => self.winner(&key).map(Some),
        }
    }

    /// Gives the shard back: clears the owner of the head when it still
    /// names this process at `term` for incarnation `index_uuid`, keeping
    /// the term, the uuid and the writers: the caller has published
    /// everything it acknowledged, so no successor needs its log, and one
    /// naming it would make the same process replay its own log for
    /// nothing. The swap
    /// is conditional on the generation read, so a head that moved is left. Answers whether it released: 2
    /// requests.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn release(
        &self,
        index: &str,
        shard: u32,
        node_id: &str,
        ephemeral_id: &str,
        term: i64,
        index_uuid: &str,
    ) -> Result<bool, ClusterError> {
        if let Some(member) = self.member_of(index, shard, Some(index_uuid))? {
            return self.release_member(&member, index, node_id, ephemeral_id, term);
        }
        let key = shard_head_key(&self.base, index, shard);
        let Some((generation, current)) = self.read_raw(&key)? else {
            return Ok(false);
        };
        if current.term != term
            || !current.owned_by(node_id, ephemeral_id)
            || current.owner_ephemeral_id.is_none() // a head naming a node alone is never given back
            || current
                .index_uuid
                .as_deref()
                .is_some_and(|u| u != index_uuid)
        {
            return Ok(false);
        }
        let mut next = current;
        next.owner_node_id = None;
        next.owner_ephemeral_id = None;
        next.lease_expires_at_millis = 0;
        Ok(matches!(
            self.state.swap(&key, generation, &next.to_bytes()?)?,
            SwapOutcome::Applied(_)
        ))
    }

    /// Hands the shard to another process in one swap: when the head still
    /// names this process at `term` for incarnation `index_uuid`, it is
    /// written naming `to` (`(node id, ephemeral id)`) at `term + 1`, with a
    /// fresh claim and the same uuid and writers: a release and a take
    /// folded into one swap by the current owner, who has published
    /// everything it acknowledged. Answers the head written, or `None` when
    /// the head moved, names someone else, or is a bucket's member (those
    /// are given back and taken as before): 2 requests, after the
    /// descriptor read that finds whether the index is bucketed.
    /// [`Self::transfer_read`] and [`Self::transfer_swap`] are its two
    /// halves.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn transfer(
        &self,
        index: &str,
        shard: u32,
        from: (&str, &str),
        term: i64,
        index_uuid: &str,
        to: (&str, &str),
    ) -> Result<Option<ShardHead>, ClusterError> {
        match self.transfer_read(index, shard, from, term, index_uuid, to.0)? {
            Some(read) => self.transfer_swap(read, to),
            None => Ok(None),
        }
    }

    /// The first half of [`Self::transfer`]: the head read, when it may be
    /// handed from `(node_id, ephemeral_id)` at `term` to node `to_node`.
    /// The holder reads it before it holds its writes back, so the pause
    /// is the swap alone: a head is written only by its holder until it
    /// lets go, so the generation read stays the head's. 1 request, after
    /// the descriptor read that finds whether the index is bucketed.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn transfer_read(
        &self,
        index: &str,
        shard: u32,
        (node_id, ephemeral_id): (&str, &str),
        term: i64,
        index_uuid: &str,
        to_node: &str,
    ) -> Result<Option<TransferRead>, ClusterError> {
        if self.member_of(index, shard, Some(index_uuid))?.is_some() {
            return Ok(None);
        }
        let key = shard_head_key(&self.base, index, shard);
        let Some((generation, current)) = self.read_raw(&key)? else {
            return Ok(None);
        };
        // As `release`'s checks, and stricter in two ways: a head with no
        // uuid is not handed on (the move falls back to a release), nor one
        // to this node itself.
        if current.term != term
            || !current.owned_by(node_id, ephemeral_id)
            || current.owner_ephemeral_id.is_none()
            || current.index_uuid.as_deref() != Some(index_uuid)
            || to_node == node_id
        {
            return Ok(None);
        }
        Ok(Some(TransferRead {
            key,
            generation,
            head: current,
        }))
    }

    /// The second half of [`Self::transfer`]: the head `read` written
    /// naming `to` at its term plus one, conditional on the generation
    /// read. Answers the head written, or `None` when the head changed
    /// since: 1 request.
    ///
    /// # Errors
    ///
    /// The store failing.
    pub fn transfer_swap(
        &self,
        read: TransferRead,
        (to_node, to_ephemeral): (&str, &str),
    ) -> Result<Option<ShardHead>, ClusterError> {
        let mut next = read.head;
        next.term = next.term.saturating_add(1);
        // ALLOC: the ids of one head a transfer.
        next.owner_node_id = Some(to_node.to_owned());
        next.owner_ephemeral_id = Some(to_ephemeral.to_owned());
        next.lease_expires_at_millis = self
            .clock
            .now_millis()
            .saturating_add(self.lease_ttl_millis);
        Ok(
            match self
                .state
                .swap(&read.key, read.generation, &next.to_bytes()?)?
            {
                SwapOutcome::Applied(_) => Some(next),
                SwapOutcome::Conflict(_) => None,
            },
        )
    }

    /// The head a lost race left: the winner's.
    fn winner(&self, key: &str) -> Result<Acquisition, ClusterError> {
        match self.read_raw(key)? {
            Some((_, head)) => Ok(Acquisition::HeldByAnother(head)),
            None => Err(ClusterError::Heads(
                "a shard head vanished after a lost race",
            )),
        }
    }
}
