//! Opening a shard whose head this node now holds: over a hand-over's
//! standby, empty, from local copies, or restored from the bucket, each
//! told the bytes of the commit it restores so the role can charge them
//! before reading it (ADR 0219).

use oss_format::{ShardHead, ShardRef};
use oss_writer::bulk::IndexInfo;

use super::super::WriterRole;
use super::super::memory::commit_bytes;
use super::super::open_logged::Adopting;
use super::super::takeover::Opening;
use super::adopt::Transferred;
use super::{HeadOpener, OpenRefused};

/// What the open of a held shard starts from.
pub(super) struct Held {
    /// The hand-over it was given, if any.
    pub(super) handed: Option<Transferred>,
    /// The head won.
    pub(super) head: ShardHead,
    /// The node the head was taken from, if any.
    pub(super) predecessor: Option<String>,
    /// The commit register as read once the head was won.
    pub(super) register: Option<(Vec<u8>, u64)>,
    /// A bucket member's commit: its manifest's bytes and version.
    pub(super) member: Option<(Vec<u8>, u64)>,
    /// Whether the index is a bucket member.
    pub(super) bucketed: bool,
    /// A logged commit to adopt, when one is newer than the register.
    pub(super) adopting: Option<Adopting>,
    /// Whether the shard is kept on node disks.
    pub(super) on_disks: bool,
    /// Whether the shard woke here from hibernation.
    pub(super) woke: bool,
    /// Whether the shard has a commit or writers to replay.
    pub(super) history: bool,
}

impl HeadOpener {
    /// Opens shard `shard` of `index` (at `at`) from `held`.
    pub(super) fn open_held(
        &self,
        role: &WriterRole,
        (index, shard, at): (&IndexInfo, u32, &ShardRef<'_>),
        mut opening: Opening<'_>,
        held: Held,
    ) -> Result<(), OpenRefused> {
        let Held {
            handed,
            head,
            predecessor,
            register,
            member,
            bucketed,
            adopting,
            on_disks,
            woke,
            history,
        } = held;
        // The commit the restore reads: a bucket member's, else the register's.
        let stored = member
            .as_ref()
            .or(register.as_ref())
            .map_or(0, |(bytes, _)| commit_bytes(bytes));
        if let Some(handed) = handed {
            // On node disks: what the standby lacks is kept from holders, the
            // old holder first, and read from local copies.
            let (local, seed) = if on_disks {
                let taker = (head.term, false, handed.from.as_deref());
                self.keep_taken(role, at, register.as_ref(), taker)?
            } else {
                (None, None)
            };
            opening.commit_bytes = stored;
            let reads = (at, register, local.as_deref());
            self.open_transferred(role, (index, shard), handed, opening, reads)?;
            self.seed_taken(role, at, seed);
            return Ok(());
        }
        opening.commit_bytes = stored;
        match self.takeover.as_ref().filter(|_| history) {
            None => role
                .open_shard_from(index, shard, head.term, opening, |_| Ok(()), |_| Ok(None))
                .map(|_| ())?,
            // On node disks: kept from holders, restored from local copies.
            // A shard woken here restores the sets this node kept.
            Some(takeover) if on_disks => {
                let register = register.as_ref();
                let taker = (head.term, woke, predecessor.as_deref());
                let (local, seed) = self.keep_taken(role, at, register, taker)?;
                // Planted first: the take's claim keeps its own copy over it.
                self.seed_taken(role, at, seed);
                role.open_taken(index, shard, &head, opening, (takeover, None), |dir| {
                    self.restore_local(dir, at, register, local.as_deref())
                })?;
            }
            Some(takeover) => {
                let mut first_opening = opening.clone();
                if let Some(a) = &adopting {
                    first_opening.commit_bytes = commit_bytes(&a.candidate.manifest);
                }
                let first = role.open_taken(
                    index,
                    shard,
                    &head,
                    first_opening,
                    (takeover, adopting.as_ref()),
                    |dir| self.restore_into(dir, at, bucketed, &member, adopting.as_ref()),
                );
                match (first, adopting.is_some()) {
                    // A logged commit that did not open, restore or swap is a
                    // hint that failed: once more, from the register alone.
                    // Never around a memory refusal: the retry would replay
                    // the same log onto a smaller reservation.
                    (Err(e), true) if !e.starts_with(super::super::memory::REFUSED) => role
                        .open_taken(index, shard, &head, opening, (takeover, None), |dir| {
                            self.restore_into(dir, at, bucketed, &member, None)
                        })?,
                    (first, _) => first?,
                }
            }
        }
        Ok(())
    }
}
