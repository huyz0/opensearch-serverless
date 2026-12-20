//! What a holder keeps pinned for one held shard in EBS mode
//! (docs/specs/ebs-copy-confirm): the extents of the commits it was asked
//! to confirm, kept until the register's generation proves they can go.
//!
//! A commit is keyed by its writer's term and the commit-register
//! generation it is published over. A writer asks only over a generation
//! it read from the register, and the register's generation only grows. So
//! a request over generation `g` proves the register reached `g`: the
//! latest published commit was published over some generation below `g`,
//! and of the generations this holder kept a set for, none lies between
//! that one and `g` (the register never held it). Every set below the
//! newest one below `g` can go, whoever wrote it and whatever its term: a
//! deposed writer whose swap still wins is covered as well as the writer
//! that followed it. A request below a generation already seen cannot
//! publish (the register is past it) and is refused. Pure: the caller
//! copies, names and deletes.
//!
//! A take claims the register before its first publish (the claim): it
//! swaps the commit the register holds back in under its own term, so a
//! deposed writer's swap over the same generation loses. The claim's files
//! are that commit's, which every claim over the generation shares, so a
//! holder keeps one claim set a generation, beside the
//! [`MAX_AT_GENERATION`] writers' sets: a claim at a newer term takes the
//! older claim's set over, and one at an older term is stale. Retakes
//! during an outage therefore never fill a generation: each claims, and
//! the writer whose claim lands publishes over the next generation.
//!
//! The premise, which the writer keeps (the spec's obligations on the
//! writer's gate): the generation is the shard's own commit counter, which
//! only grows and which only the shard's own swaps advance, and a writer
//! swaps a commit only over the generation it asked its holders over (a
//! lost swap asks again over the new generation first).

use std::collections::{BTreeMap, BTreeSet};

/// A commit's key: the writer's term and the register generation it is
/// published over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitKey {
    /// The writer's term.
    pub term: u64,
    /// The commit register's generation the commit is published over.
    pub generation: u64,
}

/// The most writers' sets kept over one generation, besides its claim
/// set; another writer's request over it is refused until a publish moves
/// the register on.
pub const MAX_AT_GENERATION: usize = 4;

/// Why a request was not applied: nothing was added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinRefusal {
    /// Over a generation the register is past already: it cannot publish.
    Stale,
    /// An increment whose base this holder does not hold: resend the whole
    /// list.
    NeedWhole,
    /// [`MAX_AT_GENERATION`] writers' sets are kept over this generation
    /// already: ask another node.
    TooManyTerms,
}

/// One request's shape: whether its files are (part of) the commit's whole
/// list, or else the files it adds to a base commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Files {
    /// The commit's whole list, or one part of it.
    Whole,
    /// New files over the commit `base`, which this holder holds.
    Over(CommitKey),
    /// A take's claim: the commit the register holds, swapped back in
    /// under the request's term. Its files are that commit's whole list or
    /// a part of it (`None`), or what it adds to `base` (`Some`). Kept as
    /// the generation's one claim set, never refused for the writers' sets
    /// kept over it.
    Claim(Option<CommitKey>),
}

/// What [`ShardPins::apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied<E> {
    /// The extents no kept set names any more: the caller may let them go.
    /// Set whether or not the request was refused, since the request's
    /// generation proves them superseded either way.
    pub released: Vec<E>,
    /// Why the request's files were not added, if they were not.
    pub refused: Option<PinRefusal>,
}

/// A held shard's pinned sets, by commit key in generation order.
#[derive(Debug, Clone)]
pub struct ShardPins<E> {
    /// By (generation, term): at most two generations, the newest below the
    /// last request's and that one, each with at most
    /// [`MAX_AT_GENERATION`] sets.
    sets: BTreeMap<(u64, u64), BTreeSet<E>>,
    /// By generation, the term of its claim set, which `sets` holds: at
    /// most one a kept generation. Not written by [`Self::each`]: a set
    /// restored counts as a writer's.
    claims: BTreeMap<u64, u64>,
}

impl<E> Default for ShardPins<E> {
    fn default() -> Self {
        Self {
            // ALLOC: none until a set is kept.
            sets: BTreeMap::new(),
            // ALLOC: none until a claim is kept.
            claims: BTreeMap::new(),
        }
    }
}

impl<E: Ord + Clone> ShardPins<E> {
    /// Nothing pinned.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `key`'s set is kept: a copy for a key no longer kept is not
    /// confirmed.
    #[must_use]
    pub fn keeps(&self, key: CommitKey) -> bool {
        self.sets.contains_key(&(key.generation, key.term))
    }

    /// Whether `extent` is in some kept set.
    #[must_use]
    pub fn pins(&self, extent: &E) -> bool {
        self.sets.values().any(|set| set.contains(extent))
    }

    /// Every pinned extent, once.
    #[must_use]
    pub fn pinned(&self) -> BTreeSet<E> {
        // ALLOC: one entry a pinned extent, bounded by the sets kept.
        self.sets.values().flatten().cloned().collect()
    }

    /// How many sets are kept.
    #[must_use]
    pub fn sets(&self) -> usize {
        self.sets.len()
    }

    /// How many extents the kept sets store, counted once a set: what they
    /// take in memory.
    #[must_use]
    pub fn stored(&self) -> usize {
        self.sets.values().map(BTreeSet::len).sum()
    }

    /// The extents `key`'s set holds, if it is kept.
    #[must_use]
    pub fn set(&self, key: CommitKey) -> Option<&BTreeSet<E>> {
        self.sets.get(&(key.generation, key.term))
    }

    /// The key of the claim set kept over `generation`, if any.
    #[must_use]
    pub fn claim_at(&self, generation: u64) -> Option<CommitKey> {
        self.claims
            .get(&generation)
            .map(|&term| CommitKey { term, generation })
    }

    /// Whether nothing is pinned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// Applies one request for commit `key` naming `extents`: first lets go
    /// of the sets its generation proves superseded (those below the newest
    /// kept generation below it), then adds its extents to `key`'s set, an
    /// increment with its base's extents.
    ///
    /// Refused, adding nothing: a request below the newest generation kept
    /// ([`PinRefusal::Stale`]); an increment whose base is not kept
    /// ([`PinRefusal::NeedWhole`]); a new writer's set over a generation
    /// that has [`MAX_AT_GENERATION`] already ([`PinRefusal::TooManyTerms`]);
    /// a claim at an older term than the generation's claim set
    /// ([`PinRefusal::Stale`]).
    pub fn apply(&mut self, key: CommitKey, files: Files, extents: &[E]) -> Applied<E> {
        let mut released = self.release_below(key.generation);
        let refused = self.add(key, files, extents).err();
        // The request may pin again what a set let go named.
        released.retain(|e| !self.pins(e));
        Applied { released, refused }
    }

    /// Lets go of every set below the newest kept generation below `g`, as
    /// a request over `g` proves superseded; returns the extents no kept
    /// set names any more.
    pub fn release_below(&mut self, g: u64) -> Vec<E> {
        let Some(newest) = self
            .sets
            .range(..(g, 0))
            .next_back()
            .map(|((generation, _), _)| *generation)
        else {
            // ALLOC: none: nothing is let go.
            return Vec::new();
        };
        self.split_below(newest)
    }

    /// Lets go of every set below generation `g`, the newest kept one
    /// too, keeping `g` and above: a writer's release after its commit
    /// over `g` was published, which no set below can count towards
    /// (docs/specs/ebs-disk-weights). Returns the extents no kept set
    /// names any more. Pins left empty no longer know which generation was
    /// last seen, so a late request below `g` is taken, not refused stale:
    /// a set that cannot count, kept until a later request lets it go.
    pub fn drop_below(&mut self, g: u64) -> Vec<E> {
        self.split_below(g)
    }

    /// Lets go of every set below generation `g`, and of their claims.
    fn split_below(&mut self, g: u64) -> Vec<E> {
        self.claims = self.claims.split_off(&g);
        let kept = self.sets.split_off(&(g, 0));
        let dropped = std::mem::replace(&mut self.sets, kept);
        // ALLOC: one entry an extent of the sets let go, bounded by them.
        let mut released: BTreeSet<E> = dropped.into_values().flatten().collect();
        released.retain(|e| !self.pins(e));
        released.into_iter().collect()
    }

    /// Lets go of the one set kept for `key`, keeping every other: a
    /// writer's own set for a commit its node can no longer publish, since
    /// the same node took the shard again at a newer term over the same
    /// generation. Returns the extents no kept set names any more; a key
    /// not kept is no change.
    pub fn drop_set(&mut self, key: CommitKey) -> Vec<E> {
        let Some(dropped) = self.sets.remove(&(key.generation, key.term)) else {
            // ALLOC: none: nothing is let go.
            return Vec::new();
        };
        if self.claims.get(&key.generation) == Some(&key.term) {
            self.claims.remove(&key.generation);
        }
        // ALLOC: one entry an extent of the set let go, bounded by it.
        dropped.into_iter().filter(|e| !self.pins(e)).collect()
    }

    fn add(&mut self, key: CommitKey, files: Files, extents: &[E]) -> Result<(), PinRefusal> {
        let newest = self
            .sets
            .keys()
            .next_back()
            .map(|(generation, _)| *generation);
        if newest.is_some_and(|n| key.generation < n) {
            return Err(PinRefusal::Stale);
        }
        let slot = (key.generation, key.term);
        let (base, claim) = match files {
            Files::Whole => (None, false),
            Files::Over(base) => (Some(base), false),
            Files::Claim(base) => (base, true),
        };
        let claimed = self.claims.get(&key.generation).copied();
        if claim && claimed.is_some_and(|t| t > key.term) {
            return Err(PinRefusal::Stale);
        }
        let base = match base {
            None => None,
            Some(base) => Some(
                self.sets
                    .get(&(base.generation, base.term))
                    .ok_or(PinRefusal::NeedWhole)?,
            ),
        };
        if !claim && !self.sets.contains_key(&slot) {
            let claims = usize::from(claimed.is_some());
            let at = self
                .sets
                .range((key.generation, 0)..=(key.generation, u64::MAX))
                .count();
            if at.saturating_sub(claims) >= MAX_AT_GENERATION {
                return Err(PinRefusal::TooManyTerms);
            }
        }
        // ALLOC: one entry an extent of the request and its base, bounded by
        // the commit's files.
        let mut add: Vec<E> = base.into_iter().flatten().cloned().collect();
        add.extend(extents.iter().cloned());
        if claim {
            // A newer claim takes the older one's set over: the files are
            // the same commit's, so nothing is let go.
            if let Some(older) = claimed.filter(|&t| t < key.term)
                && let Some(set) = self.sets.remove(&(key.generation, older))
            {
                add.extend(set);
            }
            self.claims.insert(key.generation, key.term);
        }
        self.sets.entry(slot).or_default().extend(add);
        Ok(())
    }

    /// Every kept set with its key, in generation order: what a snapshot
    /// of these pins writes.
    pub fn each(&self) -> impl Iterator<Item = (CommitKey, &BTreeSet<E>)> {
        self.sets
            .iter()
            .map(|(&(generation, term), set)| (CommitKey { term, generation }, set))
    }

    /// Adds `extents` to `key`'s set with no check: restores a set a
    /// snapshot of these pins wrote, never a request's.
    pub fn restore(&mut self, key: CommitKey, extents: impl IntoIterator<Item = E>) {
        self.sets
            .entry((key.generation, key.term))
            .or_default()
            .extend(extents);
    }

    /// The keys of the claim sets kept, in generation order: what a
    /// snapshot of these pins writes after the sets.
    pub fn claims(&self) -> impl Iterator<Item = CommitKey> + '_ {
        self.claims
            .iter()
            .map(|(&generation, &term)| CommitKey { term, generation })
    }

    /// Marks `key`'s set as its generation's claim set, with no check:
    /// restores what a snapshot of these pins wrote, never a request's.
    pub fn restore_claim(&mut self, key: CommitKey) {
        self.claims.insert(key.generation, key.term);
    }

    /// Lets go of everything (a drain or repair gave the shard up).
    /// Returns what was pinned.
    pub fn clear(&mut self) -> BTreeSet<E> {
        let all = self.pinned();
        self.sets.clear();
        self.claims.clear();
        all
    }
}
