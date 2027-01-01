//! What a [`DescriptorStore`] is wired to beyond its registers' keys: the
//! register store, the change stripes and the change listener.

use std::sync::Arc;

use oss_blob::state::StateStore;

use super::{DescriptorStore, Listener, prefix};
use crate::changes::ChangeStripes;
use oss_format::IndexRecord;

use crate::MetaError;

impl DescriptorStore {
    /// This store with its registers in `state`, not the object store's,
    /// its change stripes and the shards' registers it names included;
    /// every node of a deployment must use the same. The object store
    /// still holds the indices' data.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.stripes = self
            .stripes
            .take()
            .map(|stripes| stripes.with_state(Arc::clone(&state)));
        self.shard_state = Arc::clone(&state);
        self.shards_elsewhere = true;
        self.state = state;
        self.registers_elsewhere = true;
        self
    }

    /// This store with the shards' registers it names (commit registers,
    /// shard heads) in `state`, wherever the catalog is.
    #[must_use]
    pub fn with_shard_registers(mut self, state: Arc<dyn StateStore>) -> Self {
        self.shard_state = state;
        self.shards_elsewhere = true;
        self
    }

    /// This store with the shards' registers it names (commit registers,
    /// shard heads) in the object store's own, wherever the catalog is:
    /// for a deployment that moved its catalog only.
    #[must_use]
    pub fn with_shard_registers_in_the_object_store(mut self) -> Self {
        // ALLOC: one adapter a store, at its construction.
        self.shard_state = Arc::new(oss_blob::state::BlobState::new(Arc::clone(&self.store)));
        self.shards_elsewhere = false;
        self
    }

    /// Whether the catalog's registers are not the object store's own.
    #[must_use]
    pub fn registers_elsewhere(&self) -> bool {
        self.registers_elsewhere
    }

    /// The register store the shards of this catalog's indices keep their
    /// registers in (commit manifests, shard heads): where every reader of
    /// them must read.
    #[must_use]
    pub fn shard_registers(&self) -> &Arc<dyn StateStore> {
        &self.shard_state
    }

    /// Whether [`Self::shard_registers`] is not the object store's own, so a
    /// purge that lists and deletes a shard's blobs must remove its commit
    /// register there too.
    #[must_use]
    pub fn shard_registers_elsewhere(&self) -> bool {
        self.shards_elsewhere
    }

    /// Records every update and delete of a descriptor in its change
    /// stripe, as the Java's `recordChangesIn`. Every node of a deployment
    /// must record them for any writer to confirm an index by its stripe.
    /// An update then costs a stripe read and swap more, a delete two. The
    /// stripes live in this store's registers, wherever `stripes` was
    /// built, so the two never split.
    #[must_use]
    pub fn record_changes_in(mut self, stripes: ChangeStripes) -> Self {
        self.stripes = Some(stripes.with_state(Arc::clone(&self.state)));
        self
    }

    /// Records each index and alias create in its change stripe too, before
    /// it is applied, while `on` is set, so a node that keeps a name as
    /// absent sees it created within one confirmation. A create then costs
    /// a stripe read and swap more, and is refused when the stripe cannot
    /// be written. Unset, a create is recorded nowhere, as the Java's.
    #[must_use]
    pub fn bump_creates_while(mut self, on: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.create_bumps = Some(on);
        self
    }

    /// Asks `check` before each index and alias create, before anything is
    /// recorded or written: its refusal refuses the create. Unset, nothing
    /// is asked.
    #[must_use]
    pub fn check_creates_with(mut self, check: Arc<dyn CreateCheck>) -> Self {
        self.create_check = Some(check);
        self
    }

    /// Asks `check` before every index and alias create, ahead of the
    /// store's own check and of a check a create gives in its place
    /// ([`DescriptorStore::create_checked`]): a rule no create bypasses, such
    /// as which of several clusters may hold a name. Unset, nothing is asked.
    #[must_use]
    pub fn place_creates_with(mut self, check: Arc<dyn CreateCheck>) -> Self {
        self.place_check = Some(check);
        self
    }

    /// Tells `listener` the name of each record this store creates, updates
    /// or deletes, once the change applied, as the Java's `onChanged`: a
    /// node's routing cache forgets the name, so its next request reads
    /// the change. One listener a store: a later call replaces it, and a
    /// cache only sees the changes of the store wired to it.
    #[must_use]
    pub fn on_changed(mut self, listener: Listener) -> Self {
        self.on_changed = Some(listener);
        self
    }

    /// Whether the create check would let `name` be created now, asked
    /// before the work a create does ahead of its register, so a refusal
    /// costs nothing more. The create asks again.
    ///
    /// # Errors
    ///
    /// The check's refusal.
    pub fn check_create(&self, name: &str) -> Result<(), crate::MetaError> {
        self.placed(name)?;
        match &self.create_check {
            Some(check) => check.check(name),
            None => Ok(()),
        }
    }

    /// [`DescriptorStore::check_create`] for a copy arriving in a move: the
    /// place check is asked [`CreateCheck::check_arriving`].
    ///
    /// # Errors
    ///
    /// The checks' refusal.
    pub fn check_create_arriving(&self, name: &str) -> Result<(), crate::MetaError> {
        self.check_place_arriving(name)?;
        match &self.create_check {
            Some(check) => check.check(name),
            None => Ok(()),
        }
    }

    /// Records a create about to be applied, while create bumps are on. A
    /// failure refuses the create: a route node keeping the name absent
    /// would otherwise not see it. A name no stripe holds is not recorded.
    pub(super) fn about_to_create(&self, name: &str) -> Result<(), crate::MetaError> {
        self.placed(name)?;
        if let Some(check) = &self.create_check {
            check.check(name)?;
        }
        self.bump_create(name)
    }

    /// Creates the index `record` names as [`DescriptorStore::create`]
    /// does, asking `check` in place of the store's own create check: the
    /// create of a name the store's check refuses by design, such as an
    /// index released from a stock cluster, which that cluster still holds
    /// while it is created here. The change stripe is bumped as for any
    /// create, and the store's own check is not asked.
    ///
    /// # Errors
    ///
    /// As [`DescriptorStore::create`], and `check`'s refusal or the place
    /// check's ([`DescriptorStore::place_creates_with`]), before anything is
    /// written.
    pub fn create_checked(
        &self,
        record: &IndexRecord<'_>,
        check: &dyn CreateCheck,
        now_millis: i64,
        buf: &mut [u8],
    ) -> Result<u64, MetaError> {
        self.create_asking(record, Some((check, false)), now_millis, buf)
    }

    /// [`DescriptorStore::create_checked`] for a copy arriving from another
    /// cluster in a move: the place check is asked
    /// [`CreateCheck::check_arriving`], which lets a name be created in a
    /// slot that moves to this cluster.
    ///
    /// # Errors
    ///
    /// As [`DescriptorStore::create_checked`].
    pub fn create_arriving(
        &self,
        record: &IndexRecord<'_>,
        check: &dyn CreateCheck,
        now_millis: i64,
        buf: &mut [u8],
    ) -> Result<u64, MetaError> {
        self.create_asking(record, Some((check, true)), now_millis, buf)
    }

    /// [`DescriptorStore::create_alias`] for an alias or data stream
    /// arriving in a slot move: the place check is asked in its arriving
    /// form ([`CreateCheck::check_arriving`]), then the store's own check.
    ///
    /// # Errors
    ///
    /// As [`DescriptorStore::create_alias`].
    pub fn create_alias_arriving(
        &self,
        record: &oss_format::AliasRecord<'_>,
        now_millis: i64,
        buf: &mut [u8],
    ) -> Result<u64, MetaError> {
        let key = self.key(&record.name)?;
        let len = record.write(buf)?;
        self.check_place_arriving(&record.name)?;
        if let Some(check) = &self.create_check {
            check.check(&record.name)?;
        }
        self.bump_create(&record.name)?;
        let generation = self.create_value(&key, prefix(buf, len), now_millis)?;
        self.applied(&record.name);
        Ok(generation)
    }

    /// Creates the index `record` names, asking `check`, or the store's own
    /// check when it is `None`, then bumping its change stripe.
    pub(super) fn create_asking(
        &self,
        record: &IndexRecord<'_>,
        check: Option<(&dyn CreateCheck, bool)>,
        now_millis: i64,
        buf: &mut [u8],
    ) -> Result<u64, MetaError> {
        let key = self.key(&record.name)?;
        let len = record.write(buf)?;
        match check {
            Some((check, arriving)) => {
                if arriving {
                    self.check_place_arriving(&record.name)?;
                } else {
                    self.placed(&record.name)?;
                }
                check.check(&record.name)?;
                self.bump_create(&record.name)?;
            }
            None => self.about_to_create(&record.name)?,
        }
        let generation = self.create_value(&key, prefix(buf, len), now_millis)?;
        self.applied(&record.name);
        Ok(generation)
    }

    /// Whether the place check alone would let `name` be created now, for
    /// a create that gives its own check in the store's check's place.
    ///
    /// # Errors
    ///
    /// The place check's refusal.
    pub fn check_place(&self, name: &str) -> Result<(), crate::MetaError> {
        self.placed(name)
    }

    /// [`DescriptorStore::check_place`] for a copy arriving in a move
    /// ([`DescriptorStore::create_arriving`]).
    ///
    /// # Errors
    ///
    /// The place check's refusal.
    pub fn check_place_arriving(&self, name: &str) -> Result<(), crate::MetaError> {
        match &self.place_check {
            Some(check) => check.check_arriving(name),
            None => Ok(()),
        }
    }

    /// The place check's answer for `name`; none set lets it be created.
    fn placed(&self, name: &str) -> Result<(), crate::MetaError> {
        match &self.place_check {
            Some(check) => check.check(name),
            None => Ok(()),
        }
    }

    /// Bumps `name`'s change stripe for a create about to be applied, while
    /// create bumps are on.
    fn bump_create(&self, name: &str) -> Result<(), crate::MetaError> {
        let on = self
            .create_bumps
            .as_ref()
            .is_some_and(|on| on.load(std::sync::atomic::Ordering::Relaxed));
        match &self.stripes {
            Some(stripes) if on && ChangeStripes::holds(name) => {
                stripes.bump(name, crate::ChangeKind::Changed)
            }
            _ => Ok(()),
        }
    }
}

/// A check a store asks before it creates an index or alias of a name.
pub trait CreateCheck: Send + Sync {
    /// Whether `name` may be created here.
    ///
    /// # Errors
    ///
    /// The refusal, as [`crate::MetaError::Refused`] or any other.
    fn check(&self, name: &str) -> Result<(), crate::MetaError>;

    /// Whether `name` may be deleted here; [`Self::check`] unless a rule
    /// keeps deletes apart from other changes.
    ///
    /// # Errors
    ///
    /// The refusal, as [`Self::check`]'s.
    fn check_delete(&self, name: &str) -> Result<(), crate::MetaError> {
        self.check(name)
    }

    /// Whether a change check may meet a sealed record: true while slots
    /// can move, when a change asks first about the names it changes
    /// later, at one read each.
    fn moves(&self) -> bool {
        false
    }

    /// Whether `name` may be created here as a copy arriving from another
    /// cluster in a move: by default as [`CreateCheck::check`] says.
    ///
    /// # Errors
    ///
    /// The refusal, as [`CreateCheck::check`]'s.
    fn check_arriving(&self, name: &str) -> Result<(), crate::MetaError> {
        self.check(name)
    }
}
