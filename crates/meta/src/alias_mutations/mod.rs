//! Changing aliases so a crashed writer never leaves an index's
//! `aliased_by` hint missing for an alias that names it.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/metadata/AliasMutations.java`.
//! A mutation runs in three steps, each a compare-and-swap or conditional
//! create:
//!
//! 1. **Reserve:** the alias register is written with a pending mutation
//!    that names the members it adds and a deadline.
//! 2. **Prepare:** every member it adds gains the alias in its
//!    descriptor's `aliased_by` hint, each swap checking that the
//!    reservation still holds. Members already in the alias keep theirs,
//!    so a change costs requests per member it adds or removes, never per
//!    member it keeps; the Java reads every member.
//! 3. **Publish:** the alias register is swapped to the new membership.
//!    Hints of members it dropped are then removed.
//!
//! A writer that finds a reservation past its deadline aborts it: it
//! restores the published record, or deletes a creation that never
//! published, and removes the hints the mutation added. While a mutation
//! is pending, nothing removes the hint of a member it adds, so a published
//! alias's members always carry its hint. The hint is a superset: a reader
//! confirms each name it lists ([`AliasMutations::aliases_of`]).
//!
//! The Java also marks the alias in the search digest rollups; those are
//! not ported yet.

use std::borrow::Cow;
use std::time::Duration;

use oss_format::AliasRecord;

use crate::descriptors::{DescriptorStore, Target};
use crate::error::MetaError;
use crate::grow_buf::GrowBuf;

mod arriving;
mod detach;

/// Attempts at each step that races other writers, as the Java's.
const ATTEMPTS: usize = 4;

/// How long [`AliasMutations::resolve_for_mutation`] waits for another
/// writer's pending mutation, in total, as the Java's 250 ms.
const WAIT_MILLIS: u64 = 250;

/// The longest single pause in that wait.
const MAX_PAUSE_MILLIS: u64 = 64;

/// The time, and how a writer waits, for [`AliasMutations`].
pub struct AliasClock<'a> {
    /// Milliseconds since the epoch: deadlines are stamped and compared in
    /// it.
    pub now_millis: &'a dyn Fn() -> i64,
    /// Blocks the caller for a pause while another writer's mutation is
    /// pending.
    pub pause: &'a dyn Fn(Duration),
}

/// An alias as read for a mutation, with its register's generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasAt {
    /// The record.
    pub alias: AliasRecord<'static>,
    /// The generation to swap from.
    pub generation: u64,
}

/// What a name's register held, read for a mutation.
struct Read {
    generation: u64,
    alias: Option<AliasRecord<'static>>,
}

/// Alias mutations over one descriptor store, with the buffers they read
/// and write registers through.
pub struct AliasMutations<'a> {
    descriptors: &'a DescriptorStore,
    clock: AliasClock<'a>,
    lease_ttl_millis: i64,
    index_buf: GrowBuf<'a>,
    alias_buf: GrowBuf<'a>,
    write_buf: GrowBuf<'a>,
}

impl<'a> AliasMutations<'a> {
    /// Mutations over `descriptors`, a reservation lasting
    /// `lease_ttl_millis`, through registers of at most `register_bytes`:
    /// a longer register is refused as too large. Keep one a writer; its
    /// buffers are taken once.
    pub fn new(
        descriptors: &'a DescriptorStore,
        clock: AliasClock<'a>,
        lease_ttl_millis: i64,
        register_bytes: usize,
    ) -> Self {
        Self {
            descriptors,
            clock,
            lease_ttl_millis,
            // ALLOC: three register buffers a writer, once, `register_bytes` each.
            index_buf: GrowBuf::fixed(register_bytes),
            alias_buf: GrowBuf::fixed(register_bytes),
            write_buf: GrowBuf::fixed(register_bytes),
        }
    }

    /// Reads and writes registers through three buffers `buffer` makes
    /// instead, such as ones that start small and grow only for a record
    /// that does not fit. Only [`Self::detach_from_aliases`] grows them.
    #[must_use]
    pub fn with_buffers(mut self, buffer: impl Fn() -> GrowBuf<'a>) -> Self {
        self.index_buf = buffer();
        self.alias_buf = buffer();
        self.write_buf = buffer();
        self
    }

    /// Grows every buffer after `e`, when `e` says a record did not fit:
    /// whether any grew, so the step that failed may run again.
    fn grow_after(&mut self, e: &MetaError) -> Result<bool, MetaError> {
        let index = self.index_buf.grow_after(e)?;
        let alias = self.alias_buf.grow_after(e)?;
        Ok(self.write_buf.grow_after(e)? || index || alias)
    }

    fn now(&self) -> i64 {
        (self.clock.now_millis)()
    }

    /// When a reservation made now may be recovered by another writer.
    fn deadline(&self) -> i64 {
        self.now().max(1).saturating_add(self.lease_ttl_millis)
    }

    /// `name`'s register, the alias it holds copied out.
    fn read(&mut self, name: &str) -> Result<Read, MetaError> {
        let resolved = self.descriptors.resolve_raw(name, self.alias_buf.bytes())?;
        Ok(Read {
            generation: resolved.generation,
            alias: match resolved.target {
                Target::Alias(alias) => Some(alias.into_owned()),
                Target::Index(_) | Target::Absent => None,
            },
        })
    }

    /// Creates `alias` and adds it to each member's hint: the reservation's
    /// create, a read and swap each member, and the publishing swap. The
    /// generation it was published at.
    ///
    /// # Errors
    ///
    /// [`MetaError::AlreadyExists`] when the name is taken;
    /// [`MetaError::MissingMember`] for a member that is no index, after
    /// which the reservation is undone; [`MetaError::Superseded`] when
    /// another writer recovered the reservation first.
    pub fn create_alias(&mut self, alias: &AliasRecord<'_>) -> Result<u64, MetaError> {
        self.recover(&alias.name)?;
        let alias = alias.clone().into_owned();
        let pending = alias
            .preparing(alias.indices.clone(), self.deadline(), true)
            .ok_or(MetaError::InvalidArgument(
                "an alias to create must have no mutation pending",
            ))?;
        let reserved =
            self.descriptors
                .create_alias(&pending, self.now(), self.write_buf.bytes())?;
        self.publish(&pending, &alias, reserved)?
            .ok_or(MetaError::Superseded)
    }

    /// Replaces `before`, read at `expected`, with `alias`: reserve, prepare
    /// the members it adds, publish, then drop the hints of members it
    /// removes. `None` when another writer got there first; a `before`
    /// with a mutation pending is recovered instead, and answers `None`.
    ///
    /// # Errors
    ///
    /// [`MetaError::InvalidArgument`] when `before` and `alias` name
    /// different aliases, before any request; [`MetaError::MissingMember`]
    /// for an added member that is no index, after which the reservation is
    /// undone; [`MetaError::Superseded`] when the reservation was recovered
    /// while hints were prepared.
    pub fn update_alias(
        &mut self,
        before: &AliasRecord<'_>,
        alias: &AliasRecord<'_>,
        expected: u64,
    ) -> Result<Option<u64>, MetaError> {
        if before.name != alias.name {
            return Err(MetaError::InvalidArgument(
                "an alias update keeps the alias's name",
            ));
        }
        if before.mutation_pending() {
            self.recover(&alias.name)?;
            return Ok(None);
        }
        for index in &before.indices {
            if !alias.indices.contains(index) {
                self.check_removal(index)?;
            }
        }
        let alias = alias.clone().into_owned();
        let additions = alias
            .indices
            .iter()
            .filter(|i| !before.indices.contains(i))
            .cloned()
            // ALLOC: one entry an added member, bounded by the record.
            .collect();
        let pending = before
            .clone()
            .into_owned()
            .preparing(additions, self.deadline(), false)
            .ok_or(MetaError::InvalidArgument(
                "a published alias cannot be reserved",
            ))?;
        let Some(reserved) =
            self.descriptors
                .update_alias(&pending, expected, self.write_buf.bytes())?
        else {
            return Ok(None);
        };
        self.publish(&pending, &alias, reserved)
    }

    /// Deletes `alias`, read at `expected`, if it has not changed, then
    /// removes its members' hints. `false` when it changed first, or had a
    /// mutation pending, which is recovered.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the store fails.
    pub fn delete_alias(
        &mut self,
        alias: &AliasRecord<'_>,
        expected: u64,
    ) -> Result<bool, MetaError> {
        if alias.mutation_pending() {
            self.recover(&alias.name)?;
            return Ok(false);
        }
        for index in &alias.indices {
            self.check_removal(index)?;
        }
        let deleted = self.descriptors.delete_if_unchanged(
            &alias.name,
            crate::HeldAt::unsealed(expected),
            self.now(),
        )?;
        if deleted {
            for index in &alias.indices {
                self.remove_hint(index, &alias.name, false)?;
            }
        }
        Ok(deleted)
    }

    /// The aliases among `aliased_by`, an index's hint, that name `index`:
    /// one read each, bounded by the hint, never by how many aliases exist.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a malformed register.
    pub fn aliases_of<'n>(
        &mut self,
        index: &str,
        aliased_by: &'n [Cow<'n, str>],
    ) -> Result<Vec<&'n str>, MetaError> {
        // ALLOC: one entry a hinted name, bounded by the hint.
        let mut confirmed = Vec::new();
        for name in aliased_by {
            let resolved = self.descriptors.resolve(name, self.alias_buf.bytes())?;
            if let Target::Alias(alias) = resolved.target
                && alias.indices.iter().any(|i| i == index)
            {
                confirmed.push(name.as_ref());
            }
        }
        Ok(confirmed)
    }

    /// Reads `name` for a mutation, waiting up to 250 ms in growing pauses
    /// while another writer's mutation is pending; `None` when it is no
    /// alias, or one still being created. A record still pending after the
    /// wait is returned as it is, and a mutation from it answers `None`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a malformed register.
    pub fn resolve_for_mutation(&mut self, name: &str) -> Result<Option<AliasAt>, MetaError> {
        let mut waited = 0u64;
        let mut pause = 1u64;
        loop {
            let read = self.recover(name)?;
            let Some(alias) = read.alias else {
                return Ok(None);
            };
            if !alias.mutation_pending() || waited >= WAIT_MILLIS {
                return Ok((!alias.creation_pending()).then_some(AliasAt {
                    alias,
                    generation: read.generation,
                }));
            }
            (self.clock.pause)(Duration::from_millis(pause));
            waited = waited.saturating_add(pause);
            pause = pause.saturating_mul(2).min(MAX_PAUSE_MILLIS);
        }
    }

    /// Aborts a reservation past its deadline, up to four times, and reads
    /// what is left.
    fn recover(&mut self, name: &str) -> Result<Read, MetaError> {
        for _ in 0..ATTEMPTS {
            let read = self.read(name)?;
            let Some(alias) = &read.alias else {
                return Ok(read);
            };
            if !alias.mutation_pending() || alias.mutation_until() > self.now() {
                return Ok(read);
            }
            let alias = alias.clone();
            self.abort(&alias, read.generation)?;
        }
        self.read(name)
    }

    /// Prepares every member's hint, then publishes `target`; a failure or
    /// a lost publish undoes the reservation.
    fn publish(
        &mut self,
        pending: &AliasRecord<'static>,
        target: &AliasRecord<'static>,
        reserved: u64,
    ) -> Result<Option<u64>, MetaError> {
        let applied = match self.prepare_and_publish(pending, target, reserved) {
            Ok(applied) => applied,
            Err(e) => {
                // The first failure is the one to report; a reservation the
                // abort cannot undo is recovered after its deadline.
                let _ = self.abort(pending, reserved);
                return Err(e);
            }
        };
        if applied.is_none() {
            self.abort(pending, reserved)?;
        } else if !pending.creation_pending() {
            for index in &pending.indices {
                if !target.indices.contains(index) {
                    self.remove_hint(index, &target.name, false)?;
                }
            }
        }
        Ok(applied)
    }

    fn prepare_and_publish(
        &mut self,
        pending: &AliasRecord<'static>,
        target: &AliasRecord<'static>,
        reserved: u64,
    ) -> Result<Option<u64>, MetaError> {
        // Only the members the mutation adds: one already a member keeps its
        // hint, because every removal first reads the alias, and the
        // reservation still names it. The Java reads every member.
        for index in pending.pending_additions() {
            self.prepare_hint(index, pending, reserved)?;
        }
        self.descriptors
            .update_alias(&target.published(), reserved, self.write_buf.bytes())
    }

    /// Undoes a reservation: restores the published record, or deletes a
    /// creation, then removes the hints it added.
    fn abort(&mut self, pending: &AliasRecord<'static>, reserved: u64) -> Result<(), MetaError> {
        if pending.creation_pending() {
            self.descriptors.delete_if_unchanged(
                &pending.name,
                crate::HeldAt::unsealed(reserved),
                self.now(),
            )?;
        } else {
            self.descriptors.update_alias(
                &pending.published(),
                reserved,
                self.write_buf.bytes(),
            )?;
        }
        for index in pending.pending_additions() {
            self.remove_hint(index, &pending.name, true)?;
        }
        Ok(())
    }

    /// Adds `pending`'s alias to the hint of `index`, a member it adds, each
    /// swap after checking the reservation still holds. A hint already
    /// there is swapped again, so a removal that read the index before it
    /// loses.
    fn prepare_hint(
        &mut self,
        index: &str,
        pending: &AliasRecord<'static>,
        reserved: u64,
    ) -> Result<(), MetaError> {
        for _ in 0..ATTEMPTS {
            let current = self
                .descriptors
                .resolve_raw(index, self.index_buf.bytes())?;
            let Target::Index(mut record) = current.target else {
                // ALLOC: the missing member's name, once, for the error.
                return Err(MetaError::MissingMember(index.to_owned()));
            };
            let at = crate::HeldAt::of(&record, current.generation);
            if oss_format::is_restoring(record.settings) {
                return Err(MetaError::InvalidArgument(oss_format::RESTORING_WHY));
            }
            let owner = self
                .descriptors
                .resolve_raw(&pending.name, self.alias_buf.bytes())?;
            let holds = matches!(&owner.target, Target::Alias(a) if a.mutation_pending());
            if owner.generation != reserved || !holds {
                return Err(MetaError::Superseded);
            }
            if !record.aliased_by.contains(&pending.name) {
                // ALLOC: one name; a hint that outgrows the register fails
                // the write below, which aborts the mutation.
                record.aliased_by.push(Cow::Borrowed(&pending.name));
            }
            if self
                .descriptors
                .update(at, &record, self.write_buf.bytes())?
                .is_some()
            {
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }

    /// Refuses, before the alias changes, the removal of `index` that its
    /// hint's swap would refuse after: a member sealed or frozen for a
    /// slot move keeps every alias naming it. One read a removed member,
    /// only on a node that follows, or may yet follow, a slot map.
    fn check_removal(&mut self, index: &str) -> Result<(), MetaError> {
        if !self.descriptors.moves() {
            return Ok(());
        }
        let current = self
            .descriptors
            .resolve_raw(index, self.index_buf.bytes())?;
        match current.target {
            Target::Index(record) => self.descriptors.check_record_change(&record),
            _ => Ok(()),
        }
    }

    /// Removes `alias` from `index`'s hint unless the alias, read after the
    /// index, still protects it. With `fence`, the index is swapped even
    /// when the hint is gone, so a preparation that read it before loses.
    /// A hint left behind after four attempts, or by a member a slot move
    /// keeps unchanged, is harmless:
    /// [`AliasMutations::aliases_of`] confirms each.
    fn remove_hint(&mut self, index: &str, alias: &str, fence: bool) -> Result<(), MetaError> {
        for _ in 0..ATTEMPTS {
            let current = self
                .descriptors
                .resolve_raw(index, self.index_buf.bytes())?;
            let Target::Index(mut record) = current.target else {
                return Ok(());
            };
            let at = crate::HeldAt::of(&record, current.generation);
            let truth = self
                .descriptors
                .resolve_raw(alias, self.alias_buf.bytes())?;
            if matches!(&truth.target, Target::Alias(a) if a.protects_hint(index)) {
                return Ok(());
            }
            let had = record.aliased_by.len();
            record.aliased_by.retain(|a| a != alias);
            if record.aliased_by.len() == had && !fence {
                return Ok(());
            }
            match self.descriptors.update(at, &record, self.write_buf.bytes()) {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => {}
                // A member sealed or frozen since the alias changed keeps
                // its hint, which is harmless.
                Err(MetaError::Refused { .. }) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
