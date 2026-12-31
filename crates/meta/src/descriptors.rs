//! Index descriptors on registers: one register a name, changed only by
//! compare-and-swap.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/metadata/DescriptorStore.java`.
//! The register `indices/<name>` holds an index's descriptor, an alias, or a
//! deleted index's tombstone. The store arbitrates every race: of two
//! creates of one name one applies, of two updates from one generation one
//! applies, and a delete applies only to the generation it read.
//!
//! A deleted name keeps its register as a tombstone, unless the store
//! honours a conditional delete: a register created again then starts at a
//! fresh random generation. Either way a swap carrying a generation read
//! before the delete cannot land on the index created after it.
//!
//! Every call takes the caller's buffer, which bounds the record it reads or
//! writes; nothing here allocates on the request path.

mod admission;
mod changes;
mod wiring;
pub(crate) use changes::not_sealed;
pub use changes::{HeldAt, SLOT_SEALED, UNTIL_MOVED};
use std::sync::Arc;
pub use wiring::CreateCheck;

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobError, BlobStore, SwapOutcome};
use oss_format::ChangeKind;
use oss_format::{
    AliasRecord, IndexRecord, MAX_TOMBSTONE_BYTES, NameRecord, TOMBSTONE_PREFIX, Tombstone,
    descriptor_key, tombstone_bucket, tombstone_marker_key,
};

use crate::changes::ChangeStripes;
use crate::error::MetaError;
use crate::names::validate_index_or_alias;

/// How long after a sweep claims a tombstone its name stays refused
/// (`TOMBSTONE_REAP_HANDOFF_MILLIS`): the sweep may still be removing the old
/// index's data.
pub const REAP_HANDOFF_MILLIS: i64 = 60_000;

/// How long a sweep's claim licenses its delete
/// (`TOMBSTONE_REAP_DEADLINE_MILLIS`): well inside the handoff, so a create
/// cannot have taken the name over in between.
pub const REAP_DEADLINE_MILLIS: i64 = 10_000;

/// How long a tombstone stands before a sweep may remove it
/// (`DEFAULT_TOMBSTONE_QUARANTINE_MILLIS`): no operation carrying a generation
/// from before the delete is in flight that long.
pub const DEFAULT_QUARANTINE_MILLIS: i64 = 6 * 60 * 60 * 1000;

/// A marker bucket's span (`TOMBSTONE_BUCKET_MILLIS`): one UTC hour.
pub const BUCKET_MILLIS: i64 = 60 * 60 * 1000;

/// How a delete keeps a recreated name from meeting an old generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    /// The store refuses a delete whose register moved (S3's `If-Match` on
    /// DELETE), so the register is removed outright. Only for a store known
    /// to honour it: one that ignores the condition deletes regardless.
    Conditional,
    /// The register is swapped to a tombstone, after a marker under its
    /// hour's bucket for the sweep to find it by.
    Tombstone,
}

/// What a name resolves to, with the register's generation
/// ([`oss_blob::register::ABSENT_GENERATION`] for none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution<'b> {
    /// The register's generation, to swap from.
    pub generation: u64,
    /// What the register holds.
    pub target: Target<'b>,
}

/// What a name's register holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target<'b> {
    /// An index.
    Index(IndexRecord<'b>),
    /// An alias or a data stream.
    Alias(AliasRecord<'b>),
    /// No register, or a tombstone.
    Absent,
}

/// Index descriptors in one deployment's registers.
pub struct DescriptorStore {
    /// The object store an index's data lives in, which the lifecycle
    /// purges and whose key rules a layout must meet.
    pub(crate) store: Arc<dyn BlobStore>,
    /// The registers: names, descriptors, aliases, tombstones and their
    /// markers. By default the object store's own, one call to one call.
    pub(crate) state: Arc<dyn StateStore>,
    /// Whether `state` is not the object store's own registers.
    pub(crate) registers_elsewhere: bool,
    /// The shards' registers (commit registers, shard heads) of the indices
    /// this catalog names: by default the object store's own.
    pub(crate) shard_state: Arc<dyn StateStore>,
    /// Whether `shard_state` is not the object store's own registers, so a
    /// purge of a shard's blobs leaves its commit register to remove.
    pub(crate) shards_elsewhere: bool,
    pub(crate) base: String,
    pub(crate) deletes: DeleteMode,
    stripes: Option<ChangeStripes>,
    /// While set, a create is recorded in its stripe too.
    create_bumps: Option<Arc<std::sync::atomic::AtomicBool>>,
    create_check: Option<Arc<dyn CreateCheck>>,
    /// Asked before every create, whichever check the create asks.
    place_check: Option<Arc<dyn CreateCheck>>,
    /// Asked before every update and delete of a name.
    change_check: Option<Arc<dyn CreateCheck>>,
    on_changed: Option<Listener>,
}

/// What a store tells of each applied change: the name changed.
pub type Listener = Arc<dyn Fn(&str) + Send + Sync>;

impl DescriptorStore {
    /// The descriptors under `base` (empty, or ending in `/`) of `store`,
    /// deleted as `deletes` says.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that is not empty and does not end in
    /// `/`.
    pub fn new(
        store: Arc<dyn BlobStore>,
        base: &str,
        deletes: DeleteMode,
    ) -> Result<Self, MetaError> {
        descriptor_key(base, "probe")?;
        Ok(Self {
            // ALLOC: one adapter a store, at its construction.
            state: Arc::new(BlobState::new(Arc::clone(&store))),
            registers_elsewhere: false,
            // ALLOC: one adapter a store, at its construction.
            shard_state: Arc::new(BlobState::new(Arc::clone(&store))),
            shards_elsewhere: false,
            store,
            // ALLOC: once a store, the deployment's base.
            base: base.to_owned(),
            deletes,
            stripes: None,
            create_bumps: None,
            create_check: None,
            place_check: None,
            change_check: None,
            on_changed: None,
        })
    }

    fn applied(&self, name: &str) {
        if let Some(listener) = &self.on_changed {
            listener(name);
        }
    }

    /// Records an applied change. A failure leaves writers' mappings a
    /// little staler, and is not the caller's: the change applied.
    fn changed(&self, name: &str, kind: ChangeKind) {
        if let Some(stripes) = &self.stripes {
            // After a delete its pending entry stays, and the stripe never
            // confirms the name again: safe, and slower.
            let _ = stripes.bump(name, kind);
        }
    }

    /// Records a delete about to be applied. A failure refuses the delete:
    /// a writer could otherwise go on confirming the index by its stripe.
    /// A name a stripe cannot hold (longer than any name the rules allow,
    /// or holding a newline) is not recorded: no writer confirms it by its
    /// stripe, and its delete stays idempotent.
    fn about_to_delete(&self, name: &str) -> Result<(), MetaError> {
        match &self.stripes {
            Some(stripes) if ChangeStripes::holds(name) => {
                stripes.bump(name, ChangeKind::PendingDelete)
            }
            _ => Ok(()),
        }
    }

    /// The name's register key, once the name is checked.
    // ALLOC: one key a call, at most the base and a 255-byte name.
    fn key(&self, name: &str) -> Result<String, MetaError> {
        validate_index_or_alias(name)?;
        self.existing_key(name)
    }

    /// The register key of a name already in the store, unchecked against
    /// the name rules, as the Java's update and delete: a name a later rule
    /// refuses can still be changed and removed. It is still a single key
    /// segment (`descriptor_key` refuses `/` and dot segments).
    // ALLOC: one key a call, at most the base and the name.
    pub(crate) fn existing_key(&self, name: &str) -> Result<String, MetaError> {
        Ok(descriptor_key(&self.base, name)?)
    }

    /// Creates the index `record` names, returning its register's
    /// generation. A name never used costs one request; only a taken one is
    /// read, to tell a tombstone, which is swapped over, from a live record.
    ///
    /// # Errors
    ///
    /// [`MetaError::AlreadyExists`] when the name holds an index or alias, or
    /// a racing create or swap took it first; [`MetaError::BeingReclaimed`]
    /// when its tombstone was claimed under [`REAP_HANDOFF_MILLIS`] before
    /// `now_millis`; [`MetaError::Format`] when the record does not fit `buf`
    /// or the taken register is malformed.
    pub fn create(
        &self,
        record: &IndexRecord<'_>,
        now_millis: i64,
        buf: &mut [u8],
    ) -> Result<u64, MetaError> {
        self.create_asking(record, None, now_millis, buf)
    }

    /// Creates the alias `record` names, as an index is created: the same
    /// put-if-absent against the same key, so an alias and an index cannot
    /// share a name, and a tombstone is taken over as for an index. The
    /// register step only, as the Java's: publishing an alias goes through
    /// the alias mutation protocol, which prepares members' hints first.
    ///
    /// # Errors
    ///
    /// As [`DescriptorStore::create`].
    pub fn create_alias(
        &self,
        record: &AliasRecord<'_>,
        now_millis: i64,
        buf: &mut [u8],
    ) -> Result<u64, MetaError> {
        let key = self.key(&record.name)?;
        let len = record.write(buf)?;
        self.about_to_create(&record.name)?;
        let generation = self.create_value(&key, prefix(buf, len), now_millis)?;
        self.applied(&record.name);
        Ok(generation)
    }

    /// Replaces the alias `record` names if its register still holds
    /// `expected`; the new generation, or `None` when it moved. One swap,
    /// so moving an alias between indexes is atomic. Change stripes are not
    /// bumped, as in the Java: they confirm indexes, not aliases.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] when the record does not fit `buf`.
    pub fn update_alias(
        &self,
        record: &AliasRecord<'_>,
        expected: u64,
        buf: &mut [u8],
    ) -> Result<Option<u64>, MetaError> {
        self.check_change(&record.name)?;
        let key = self.existing_key(&record.name)?;
        let len = record.write(buf)?;
        Ok(match self.state.swap(&key, expected, prefix(buf, len))? {
            SwapOutcome::Applied(generation) => {
                self.applied(&record.name);
                Some(generation)
            }
            SwapOutcome::Conflict(_) => None,
        })
    }

    /// The Java's `createRegister`: a put-if-absent, and only for a taken
    /// name a read, to swap over a tombstone.
    fn create_value(&self, key: &str, value: &[u8], now_millis: i64) -> Result<u64, MetaError> {
        if let SwapOutcome::Applied(generation) = self.state.create(key, value)? {
            return Ok(generation);
        }
        // A tombstone is short: read into a buffer of its size, so a live
        // record of any length is never fetched whole just to be refused,
        // and one longer than the buffer is, like any non-tombstone, taken.
        let mut taken = [0u8; MAX_TOMBSTONE_BYTES];
        let current = match self.state.read(key, &mut taken) {
            Ok(Some(current)) => current,
            // Taken a moment ago and gone again: still not this create's.
            Ok(None) => return Err(MetaError::AlreadyExists),
            // The key is valid (the create took it), so the only argument
            // refused is the buffer: too long for a tombstone.
            Err(BlobError::InvalidArgument(_)) => return Err(MetaError::AlreadyExists),
            Err(e) => return Err(e.into()),
        };
        let held = prefix(&taken, current.len);
        if !held.starts_with(TOMBSTONE_PREFIX) {
            return Err(MetaError::AlreadyExists);
        }
        let reaping_at = Tombstone::parse(held)?.reaping_at;
        if reaping_at != 0 && now_millis < reaping_at.saturating_add(REAP_HANDOFF_MILLIS) {
            return Err(MetaError::BeingReclaimed);
        }
        match self.state.swap(key, current.generation, value)? {
            SwapOutcome::Applied(generation) => Ok(generation),
            SwapOutcome::Conflict(_) => Err(MetaError::AlreadyExists),
        }
    }

    /// The index named `name`, or `None` when there is none: no register, a
    /// tombstone, or an alias. The record borrows from `buf`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a malformed register: unreadable is not
    /// absent.
    pub fn get<'b>(
        &self,
        name: &str,
        buf: &'b mut [u8],
    ) -> Result<Option<IndexRecord<'b>>, MetaError> {
        Ok(match self.resolve_raw(name, buf)?.target {
            Target::Index(record) => Some(record),
            Target::Alias(_) | Target::Absent => None,
        })
    }

    /// What `name` stands for and the generation to swap from: one read.
    /// An alias still being created resolves as absent, as in the Java, with
    /// its register's generation.
    ///
    /// # Errors
    ///
    /// As [`DescriptorStore::get`].
    pub fn resolve<'b>(&self, name: &str, buf: &'b mut [u8]) -> Result<Resolution<'b>, MetaError> {
        Ok(published(self.resolve_raw(name, buf)?))
    }

    /// What `name`'s register holds and the generation to swap from, an
    /// alias still being created included: one read.
    ///
    /// # Errors
    ///
    /// As [`DescriptorStore::get`].
    pub fn resolve_raw<'b>(
        &self,
        name: &str,
        buf: &'b mut [u8],
    ) -> Result<Resolution<'b>, MetaError> {
        let key = self.key(name)?;
        let Some(read) = self.state.read(&key, buf)? else {
            return Ok(Resolution {
                generation: oss_blob::register::ABSENT_GENERATION,
                target: Target::Absent,
            });
        };
        resolution(read.generation, prefix(buf, read.len))
    }

    /// `name`'s register as it is stored: its generation and how much of
    /// `buf` it filled, or `None` for no register.
    pub(crate) fn read_value(
        &self,
        name: &str,
        buf: &mut [u8],
    ) -> Result<Option<(u64, usize)>, MetaError> {
        let key = self.key(name)?;
        Ok(self
            .state
            .read(&key, buf)?
            .map(|read| (read.generation, read.len)))
    }

    /// The generation of `name`'s register, or
    /// [`oss_blob::register::ABSENT_GENERATION`]: one read, through `buf`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the register does not fit `buf`.
    pub fn generation_of(&self, name: &str, buf: &mut [u8]) -> Result<u64, MetaError> {
        let key = self.key(name)?;
        Ok(self
            .state
            .read(&key, buf)?
            .map_or(oss_blob::register::ABSENT_GENERATION, |r| r.generation))
    }

    /// Removes `name`'s register whatever it holds; removing none succeeds.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the store fails.
    pub fn delete(&self, name: &str) -> Result<(), MetaError> {
        let key = self.existing_key(name)?;
        self.about_to_delete(name)?;
        let deleted = self.state.remove(&key);
        // Applied or failed, the attempt is over.
        self.changed(name, ChangeKind::Deleted);
        deleted?;
        self.applied(name);
        Ok(())
    }

    /// Deletes the index named `name` if its register still holds what
    /// `held` read: `false` when it moved. Refused first when the held
    /// record is sealed or the change check refuses the name. In [`DeleteMode::Tombstone`] the
    /// marker is written first, so a crash between the two leaves a marker
    /// the sweep skips rather than a tombstone it never finds.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a `now_millis` outside 1970 to 9999, which
    /// has no bucket.
    pub fn delete_if_unchanged(
        &self,
        name: &str,
        held: HeldAt,
        now_millis: i64,
    ) -> Result<bool, MetaError> {
        self.check_delete_held(name, held)?;
        self.delete_held(name, held, now_millis)
    }

    /// [`Self::delete_if_unchanged`] for a record `held` read sealed for a
    /// move that ended elsewhere: the source's retire of its copy, the one
    /// delete a seal and the change check let pass. The caller decides the
    /// move ended; a record that is not sealed is refused 409.
    ///
    /// # Errors
    ///
    /// As for [`Self::delete_if_unchanged`], and 409 when not sealed.
    pub fn delete_sealed_if_unchanged(
        &self,
        name: &str,
        held: HeldAt,
        now_millis: i64,
    ) -> Result<bool, MetaError> {
        if !held.sealed {
            return Err(not_sealed(name));
        }
        self.delete_held(name, held, now_millis)
    }

    fn delete_held(&self, name: &str, held: HeldAt, now_millis: i64) -> Result<bool, MetaError> {
        let expected = held.generation;
        let key = self.existing_key(name)?;
        self.about_to_delete(name)?;
        let deleted = self.delete_recorded(&key, name, expected, now_millis);
        // Applied, refused or failed, the attempt is over; a crash before
        // this leaves the pending entry, which is safe.
        self.changed(name, ChangeKind::Deleted);
        if matches!(deleted, Ok(true)) {
            self.applied(name);
        }
        deleted
    }

    fn delete_recorded(
        &self,
        key: &str,
        name: &str,
        expected: u64,
        now_millis: i64,
    ) -> Result<bool, MetaError> {
        if self.deletes == DeleteMode::Conditional {
            return Ok(self.state.delete(key, expected)?);
        }
        let bucket = tombstone_bucket(now_millis)?;
        let bucket = std::str::from_utf8(&bucket).unwrap_or_default();
        let marker = tombstone_marker_key(&self.base, bucket, name)?;
        self.state.put(&marker, &[])?;
        let mut tombstone = [0u8; MAX_TOMBSTONE_BYTES];
        let len = Tombstone {
            deleted_at: now_millis,
            reaping_at: 0,
        }
        .write(&mut tombstone)?;
        Ok(matches!(
            self.state.swap(key, expected, prefix(&tombstone, len))?,
            SwapOutcome::Applied(_)
        ))
    }
}

/// What a register at `generation` holding `value` resolves to, an alias
/// still being created included.
pub(crate) fn resolution(generation: u64, value: &[u8]) -> Result<Resolution<'_>, MetaError> {
    let target = match NameRecord::parse(value)? {
        NameRecord::Index(record) => Target::Index(record),
        NameRecord::Alias(alias) => Target::Alias(alias),
        NameRecord::Tombstone(_) => Target::Absent,
    };
    Ok(Resolution { generation, target })
}

/// Hides an alias still being created, as the Java's `resolve`.
pub(crate) fn published(mut resolved: Resolution<'_>) -> Resolution<'_> {
    if matches!(&resolved.target, Target::Alias(alias) if alias.creation_pending()) {
        resolved.target = Target::Absent;
    }
    resolved
}

/// The first `len` bytes of `buf`, which a write or read just filled.
fn prefix(buf: &[u8], len: usize) -> &[u8] {
    buf.get(..len).unwrap_or_default()
}
