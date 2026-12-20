//! The copy gate a shard's commit passes before its register swap
//! (docs/specs/ebs-copy-confirm, part 2c): every swap of a shard's commit
//! goes through [`ShardPublisher::swap_commit`], which asks the gate, when
//! the node gave one, whether enough holders keep the commit's files.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::SwapOutcome;
use oss_format::ManifestEntry;

use super::PublishError;
use super::packed::expired;
use super::publisher::ShardPublisher;
use super::staging::Staged;
use crate::boot_clock::BootInstant;

/// A commit about to be swapped into its register.
pub struct GateCommit<'a> {
    /// The term the manifest is written in.
    pub term: u64,
    /// The register generation the swap is over.
    pub generation: u64,
    /// Every file of the commit, as the manifest names it.
    pub entries: &'a [ManifestEntry<'a>],
    /// Where the files the register does not hold yet can be read with no
    /// request (the publisher's directory), for a gate that keeps the
    /// node's own copy. `None` on a staged or short commit's flush, which
    /// has no directory in hand: a short commit's files were offered with a
    /// source when it was first asked, a staged commit's never were, so a
    /// gate that needs its own copy must not let its shard stage.
    pub source: Option<&'a dyn oss_blob::copy::RangeSource>,
    /// A take's claim ([`ShardPublisher::claim`]): the commit the register
    /// holds, swapped back in under `term`, which holders keep as the
    /// generation's one claim set.
    pub claim: bool,
}

impl std::fmt::Debug for GateCommit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateCommit")
            .field("term", &self.term)
            .field("generation", &self.generation)
            .field("entries", &self.entries)
            .field("source", &self.source.is_some())
            .field("claim", &self.claim)
            .finish()
    }
}

/// A gate's answer for one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    /// Enough copies are kept: swap.
    Enough,
    /// Not enough copies: do not swap; the register is untouched.
    Short,
    /// A holder keeps a newer generation, so the register is past this one:
    /// do not swap, and read the register again.
    Stale,
}

/// Asks holders to keep a commit's files before it is published.
///
/// The gate never answers a conflict of its own: only the register's swap
/// does, so a publisher never takes a refusal for a lost swap.
pub trait CopyGate: Send + Sync {
    /// Whether a publish that would swap may upload its files now: `false`
    /// while the shard backs off after a short or the fleet cannot meet the
    /// rule, so a publish that cannot be confirmed costs no request.
    fn ready(&self) -> bool;

    /// Asks holders to keep `commit`, within `budget`.
    fn confirm(&self, commit: &GateCommit<'_>, budget: Duration) -> GateVerdict;

    /// Told after `commit`'s swap applied, and only then (never after a
    /// conflict, whose outcome may be unknown): holders the gate stopped
    /// asking may let go of what they kept for it (docs/specs/ebs-disk-weights).
    fn swapped(&self, _commit: &GateCommit<'_>) {}

    /// Whether the gate keeps the node's own copy of each commit, read from
    /// [`GateCommit::source`]: its shard then never stages, since a staged
    /// commit's flush carries no source.
    fn keeps_own(&self) -> bool {
        false
    }

    /// The holders that confirmed `commit` in the round that just answered
    /// [`GateVerdict::Enough`], which the manifest then names (ADR 0907);
    /// empty when it names none.
    fn holders(&self, _commit: &GateCommit<'_>) -> Vec<String> {
        // ALLOC: none: an empty list.
        Vec::new()
    }
}

/// What a swap did, and the manifest it swapped when that is not the one
/// given: the gate's holders written in (ADR 0907).
pub(super) type Swapped = (SwapOutcome, Option<Vec<u8>>);

impl ShardPublisher {
    /// Asks `gate` before every swap of this shard's commit (`Some`), or
    /// swaps with no gate (`None`, the default). Set before a publish.
    pub fn copy_gate(&mut self, gate: Option<Arc<dyn CopyGate>>) {
        self.gate = gate;
    }

    /// Whether a copy gate is set.
    #[must_use]
    pub fn has_copy_gate(&self) -> bool {
        self.gate.is_some()
    }

    /// Whether the gate keeps the node's own copy ([`CopyGate::keeps_own`]).
    #[must_use]
    pub fn gate_keeps_own(&self) -> bool {
        self.gate.as_ref().is_some_and(|g| g.keeps_own())
    }

    /// Whether a publish that swaps may start: always, with no gate. A
    /// caller checks it before work a short publish would waste, such as a
    /// takeover's restore.
    #[must_use]
    pub fn gate_ready(&self) -> bool {
        self.gate.as_ref().is_none_or(|g| g.ready())
    }

    /// The one place a shard's commit is swapped: asks the gate over
    /// `generation`, checks the pack deadline of `oldest` (the earliest pack,
    /// staged or adopted commit the manifest relies on) again after it, and
    /// only then swaps. A commit that is not `gated` is swapped as it is.
    ///
    /// # Errors
    ///
    /// [`PublishError::CopiesShort`] or [`PublishError::CopiesStale`] from
    /// the gate, [`PublishError::PackExpired`] when the gate outlasted the
    /// pack deadline, and the register's failures; the register is untouched
    /// on all but the last. The manifest swapped names the holders the
    /// gate confirmed, and is returned when it does.
    pub(super) fn swap_commit(
        &self,
        commit: &GateCommit<'_>,
        manifest: &[u8],
        oldest: Option<BootInstant>,
        gated: bool,
    ) -> Result<Swapped, PublishError> {
        let mut named = None;
        if let Some(gate) = self.gate.as_ref().filter(|_| gated) {
            let budget = oldest.map_or(self.swap_deadline, |at| {
                self.swap_deadline.saturating_sub(at.elapsed())
            });
            match gate.confirm(commit, budget) {
                GateVerdict::Enough => {}
                GateVerdict::Short => return Err(PublishError::CopiesShort),
                GateVerdict::Stale => return Err(PublishError::CopiesStale),
            }
            if oldest.is_some_and(|at| expired(at.elapsed(), self.swap_deadline)) {
                return Err(PublishError::PackExpired);
            }
            let holders = gate.holders(commit);
            // ALLOC: at most MAX_HOLDERS borrowed ids.
            let holders: Vec<&str> = holders.iter().map(String::as_str).collect();
            named = oss_format::manifest_with_holders(manifest, &holders);
        }
        let swapped = named.as_deref().unwrap_or(manifest);
        let outcome = self.register.swap(commit.generation, swapped)?;
        if let (Some(gate), SwapOutcome::Applied(_)) =
            (self.gate.as_ref().filter(|_| gated), &outcome)
        {
            gate.swapped(commit);
        }
        Ok((outcome, named))
    }

    /// Keeps a commit the gate found short as this publisher's staged
    /// commit, so the next publish uploads only what it does not name and a
    /// flush may swap it as it is.
    pub(super) fn keep_short(&mut self, mut commit: Staged) {
        if let Some(staged) = &self.staged {
            commit.oldest = commit.oldest.min(staged.oldest);
        }
        self.staged = Some(commit);
    }
}
