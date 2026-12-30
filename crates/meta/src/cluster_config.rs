//! The cluster config register: an operator's persistent settings, one
//! register a deployment.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/metadata/ClusterConfig.java`.
//! Operators write it at human rates, so an update is a read and a
//! compare-and-swap retried a few times without a pause: no lock and no
//! leader. The value is [`ClusterSettings`], which Java nodes read too.

use std::sync::Arc;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{ClusterSettings, cluster_config_key};

use crate::error::MetaError;

/// How many times an update reads and swaps before giving up to
/// contention, as the Java's.
const ATTEMPTS: u32 = 10;

/// The cluster config register of one deployment.
pub struct ClusterConfig {
    /// The object store a change is announced for.
    store: Arc<dyn BlobStore>,
    /// The register: by default the object store's own.
    state: Arc<dyn StateStore>,
    key: String,
}

/// One read of the register.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigValue {
    /// The generation read, for a later swap: [`ABSENT_GENERATION`] when
    /// nothing has ever been set.
    pub generation: u64,
    /// The settings it held, empty when nothing has ever been set.
    pub settings: ClusterSettings,
}

/// A check of an update's result, given the settings it replaced when kept.
type BeforeAfter<'a> =
    dyn Fn(Option<&ClusterSettings>, &ClusterSettings) -> Result<(), String> + 'a;

impl ClusterConfig {
    /// The register under `base` (empty, or ending in `/`) of `store`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that is not empty and does not end in
    /// `/`.
    pub fn new(store: Arc<dyn BlobStore>, base: &str) -> Result<Self, MetaError> {
        Ok(Self {
            key: cluster_config_key(base)?,
            // ALLOC: one adapter a deployment, at its construction.
            state: Arc::new(BlobState::new(Arc::clone(&store))),
            store,
        })
    }

    /// This register in `state` instead of the object store's own; changes
    /// are still announced for the object store. Every node of a
    /// deployment must use the same.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.state = state;
        self
    }

    /// Reads the settings, through `buf`: one request.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the store fails or the value does not fit
    /// `buf`; [`MetaError::Format`] for a malformed value.
    pub fn read(&self, buf: &mut [u8]) -> Result<ConfigValue, MetaError> {
        Ok(match self.state.read(&self.key, buf)? {
            Some(read) => ConfigValue {
                generation: read.generation,
                settings: ClusterSettings::parse(buf.get(..read.len).unwrap_or_default())?,
            },
            None => ConfigValue {
                generation: ABSENT_GENERATION,
                settings: ClusterSettings::default(),
            },
        })
    }

    /// Applies `changes` in order, a value setting its key and `None`
    /// removing it, merged with what the register holds; returns the
    /// settings written. Each attempt reads and then creates the register,
    /// or swaps it from the generation read; one that loses to another
    /// update reads again, up to 10 attempts, as the Java's.
    ///
    /// # Errors
    ///
    /// [`MetaError::SettingsRefused`], before anything is written, for
    /// changes that make a list, leave a `p.0` beside a `p`, or grow past
    /// [`oss_format::MAX_CLUSTER_SETTINGS_BYTES`]; [`MetaError::Contended`]
    /// when every attempt lost; [`MetaError::Format`] for a malformed value
    /// or a result that does not fit `buf`; [`MetaError::Blob`] when the
    /// store fails or the value read does not fit `buf`.
    pub fn update(
        &self,
        changes: &[(&str, Option<&str>)],
        buf: &mut [u8],
    ) -> Result<ClusterSettings, MetaError> {
        self.update_checked(changes, buf, &|_| Ok(()))
    }

    /// As [`Self::update`], and `check` judges each result before it is
    /// written: on the settings as they would stand, read in the same attempt
    /// that swaps them, so two updates that are each fine alone cannot leave
    /// together what `check` refuses.
    ///
    /// # Errors
    ///
    /// As [`Self::update`], and [`MetaError::SettingsRefused`] with
    /// `check`'s reason, before anything is written.
    pub fn update_checked(
        &self,
        changes: &[(&str, Option<&str>)],
        buf: &mut [u8],
        check: &dyn Fn(&ClusterSettings) -> Result<(), String>,
    ) -> Result<ClusterSettings, MetaError> {
        self.update_inner(changes, buf, false, &|_, after| check(after))
    }

    /// As [`Self::update_checked`], and `judge` also sees the settings the
    /// attempt read, before the changes: for a rule on how a value may
    /// change, such as one set only once.
    ///
    /// # Errors
    ///
    /// As [`Self::update_checked`].
    pub fn update_judged(
        &self,
        changes: &[(&str, Option<&str>)],
        buf: &mut [u8],
        judge: &dyn Fn(&ClusterSettings, &ClusterSettings) -> Result<(), String>,
    ) -> Result<ClusterSettings, MetaError> {
        self.update_inner(changes, buf, true, &|before, after| {
            judge(before.unwrap_or(&ClusterSettings::default()), after)
        })
    }

    fn update_inner(
        &self,
        changes: &[(&str, Option<&str>)],
        buf: &mut [u8],
        keep_before: bool,
        check: &BeforeAfter<'_>,
    ) -> Result<ClusterSettings, MetaError> {
        for _ in 0..ATTEMPTS {
            let ConfigValue {
                generation,
                mut settings,
            } = self.read(buf)?;
            // ALLOC: one copy of the settings read, at most
            // MAX_CLUSTER_SETTINGS_BYTES, only for an update judged against them.
            let before = keep_before.then(|| settings.clone());
            settings.apply(changes)?;
            check(before.as_ref(), &settings).map_err(|reason| {
                MetaError::SettingsRefused(oss_format::SettingsRefused::Invalid { reason })
            })?;
            let len = settings.write(buf)?;
            let value = buf.get(..len).unwrap_or_default();
            let outcome = if generation == ABSENT_GENERATION {
                self.state.create(&self.key, value)?
            } else {
                self.state.swap(&self.key, generation, value)?
            };
            if matches!(outcome, SwapOutcome::Applied(_)) {
                crate::change_hook::announce_change_in(
                    &self.store,
                    crate::change_hook::TOPIC_SETTINGS,
                );
                return Ok(settings);
            }
        }
        Err(MetaError::Contended)
    }

    /// The value of `key`, written as `value` when the register holds none,
    /// from `first`, a read already made: nothing more is read or written
    /// when `first` holds the key. A write that loses to another update
    /// reads again and keeps a value the other wrote, so two writers of
    /// different values agree on one; up to 10 attempts.
    ///
    /// # Errors
    ///
    /// As [`Self::update`].
    pub fn set_once(
        &self,
        key: &str,
        value: &str,
        first: ConfigValue,
        buf: &mut [u8],
    ) -> Result<String, MetaError> {
        let mut held = self.set_once_each(&[(key, value)], first, buf)?;
        // ALLOC: none; the one value asked for.
        Ok(held.pop().unwrap_or_default())
    }

    /// [`Self::set_once`] for each `(key, value)` in one write: the values
    /// the register holds, in order, each written where it held none.
    ///
    /// # Errors
    ///
    /// As [`Self::update`].
    pub fn set_once_each(
        &self,
        pairs: &[(&str, &str)],
        first: ConfigValue,
        buf: &mut [u8],
    ) -> Result<Vec<String>, MetaError> {
        self.set_once_each_or(pairs, None, first, buf)
    }

    /// [`Self::set_once_each`], except that a key missing from a register
    /// that already holds another of `pairs`' keys is written as `absent`
    /// when given, not as its own value: the other was recorded by a writer
    /// that did not know this key, read again after each lost write.
    ///
    /// # Errors
    ///
    /// As [`Self::update`].
    pub fn set_once_each_or(
        &self,
        pairs: &[(&str, &str)],
        absent: Option<&str>,
        first: ConfigValue,
        buf: &mut [u8],
    ) -> Result<Vec<String>, MetaError> {
        let mut seen = first;
        // One pass more than the writes, so a write on the last attempt
        // that lands is answered.
        for attempt in 0..=ATTEMPTS {
            // ALLOC: one entry a key asked for, a handful.
            let earlier = absent.filter(|_| {
                pairs
                    .iter()
                    .any(|(key, _)| seen.settings.get(key).is_some())
            });
            let missing: Vec<(&str, Option<&str>)> = pairs
                .iter()
                .filter(|(key, _)| seen.settings.get(key).is_none())
                .map(|(key, value)| (*key, Some(earlier.unwrap_or(*value))))
                // ALLOC: as above.
                .collect();
            if missing.is_empty() {
                // ALLOC: one value a key asked for, a handful.
                return Ok(pairs
                    .iter()
                    .map(|(key, _)| match seen.settings.get(key) {
                        Some(oss_format::Setting::Value(v)) => v.clone(),
                        // ALLOC: a list where a value belongs, named as one.
                        Some(oss_format::Setting::List(items)) => items.join(","),
                        None => String::new(),
                    })
                    // ALLOC: as above.
                    .collect());
            }
            if attempt == ATTEMPTS {
                break;
            }
            // ALLOC: the register's settings, once a write.
            let mut settings = seen.settings.clone();
            settings.apply(&missing)?;
            let len = settings.write(buf)?;
            let bytes = buf.get(..len).unwrap_or_default();
            let outcome = if seen.generation == ABSENT_GENERATION {
                self.state.create(&self.key, bytes)?
            } else {
                self.state.swap(&self.key, seen.generation, bytes)?
            };
            if matches!(outcome, SwapOutcome::Applied(_)) {
                crate::change_hook::announce_change_in(
                    &self.store,
                    crate::change_hook::TOPIC_SETTINGS,
                );
                seen.settings = settings;
                continue;
            }
            seen = self.read(buf)?;
        }
        Err(MetaError::Contended)
    }
}
