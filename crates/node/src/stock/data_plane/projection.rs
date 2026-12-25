//! The index descriptors the serverless engines read on a stock member,
//! projected from the applied state rather than kept in the bucket (ADR
//! 0218's hosting amendment; decided by three reviews, see the spec).
//!
//! The serverless writer and reader take an index's descriptor from the
//! catalog registers (`indices/<name>`), whose home is pluggable
//! (`MetaRegisters::catalog_in`). On a member that home is this store: a
//! read-only [`StateStore`] serving, for each serverless index of the last
//! applied state, the `IndexRecord` its catalog view describes: the stock
//! uuid, shard count, mapping and versions, the stock settings and the
//! index's `index.serverless.*` record. The stock cluster state is the one
//! source of truth, and no catalog request reaches the bucket.
//!
//! Every write is refused with [`BlobError::Denied`], which callers do not
//! retry: a writer's mapping growth or a split cannot change an index's
//! metadata behind the manager's back. Split settings are left out, so no
//! split starts. A register's generation moves whenever its bytes change,
//! from one counter, so a generation is never reused, across a delete and
//! a re-create of the name included.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::state::StateStore;
use oss_blob::store::ListPage;
use oss_blob::{BlobError, BlobResult};
use oss_format::{
    CLOSED_KEY, ChangeStripe, EBS_FORMAT, FormatError, IndexRecord, KEPT, PLAIN_FORMAT,
    ROUTING_SHARDS, SHARED_ROUTING_SHARDS, STRIPES, StripeEntry,
};
use oss_stock_cluster_state::wire::settings::SettingValue;

use super::super::catalog::Views;
use super::super::catalog::marker::Storage;
use super::super::catalog::view::{IndexView, Record};

/// Settings a projected descriptor leaves out: a split would rewrite the
/// layout through the catalog registers, which a member does not own.
const LEFT_OUT: &str = "index.serverless.split.";
/// `index.creation_date`, the descriptor's creation time.
const CREATED: &str = "index.creation_date";
/// `index.version.created`, the descriptor's creating version.
const CREATED_VERSION: &str = "index.version.created";
/// The largest descriptor projected: a register's bound.
const MAX_DESCRIPTOR: usize = oss_blob::register::MAX_REGISTER_VALUE;
/// Room a descriptor takes beyond its mapping, settings and names: its
/// numbers, keys and punctuation.
const DESCRIPTOR_SLACK: usize = 4096;
/// A stripe's head: `v1 `, two numbers of at most 20 characters, a space
/// and a newline.
const STRIPE_HEAD: usize = 3 + 20 + 1 + 20 + 1;

/// One register served.
#[derive(Debug, Clone)]
struct Held {
    generation: u64,
    bytes: Arc<[u8]>,
}

/// What an index's descriptor was built from: while it holds, the
/// descriptor is not built again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    uuid: String,
    mapping_version: i64,
    settings_version: i64,
    record: Option<String>,
    open: bool,
    shards: u32,
    routing_shards: u32,
}

impl Source {
    fn of(view: &IndexView) -> Self {
        Self {
            // ALLOC: one uuid and record id an index whose metadata moved.
            uuid: view.uuid.clone(),
            mapping_version: view.mapping_version,
            settings_version: view.settings_version,
            record: view.record.id().map(str::to_owned),
            open: view.open,
            shards: view.shards,
            routing_shards: view.routing_shards,
        }
    }
}

/// One change stripe's recent changes, as the serverless writer keeps them:
/// a generation that moves with every change, and the last [`KEPT`] names.
#[derive(Debug, Default)]
struct Stripe {
    generation: i64,
    entries: VecDeque<(i64, String)>,
}

/// What the last apply projected; only [`Projection::apply`] touches it.
#[derive(Debug, Default)]
struct Applied {
    /// By index name: its descriptor key and what built its descriptor.
    sources: BTreeMap<String, (String, Source)>,
    stripes: Vec<Stripe>,
    /// The last register generation handed out.
    last: u64,
}

/// A read-only catalog home over the applied state's serverless indices.
#[derive(Debug)]
pub(crate) struct Projection {
    base: String,
    applied: Mutex<Applied>,
    registers: RwLock<BTreeMap<String, Held>>,
}

/// An index the projection could not describe, named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skipped {
    /// The index.
    pub(crate) name: String,
    /// Why.
    pub(crate) why: String,
}

impl Projection {
    /// A projection holding nothing, for a deployment under `base`. Its
    /// generations start from the wall clock in microseconds, so a later
    /// process does not hand out a generation an earlier one did.
    pub(crate) fn new(base: &str) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
        Self::starting_at(base, now)
    }

    /// A projection whose first generation is `last + 1`.
    fn starting_at(base: &str, last: u64) -> Self {
        // ALLOC: one stripe log a stripe, empty until a change.
        let stripes = (0..STRIPES).map(|_| Stripe::default()).collect();
        Self {
            // ALLOC: the base, once.
            base: base.to_owned(),
            applied: Mutex::new(Applied {
                sources: BTreeMap::new(),
                stripes,
                last,
            }),
            registers: RwLock::default(),
        }
    }

    /// Projects `views`, the serverless indices of an applied state: each
    /// index's register is rewritten when what its descriptor is built
    /// from moved, and dropped when the index is gone, and the change
    /// stripe of each such name records it, so an index cache reads the
    /// descriptor again. An index whose bucket record could not be read is
    /// left out, so no copy of it opens; so is one whose descriptor cannot
    /// be written, named in the answer. Applies run one at a time.
    pub(crate) fn apply(&self, views: &Views) -> Vec<Skipped> {
        let mut applied = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: the registers that change, bounded by the applied state's
        // serverless indices and the stripes.
        let mut writes: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        // ALLOC: the names that changed, as above.
        let mut changed: Vec<String> = Vec::new();
        // ALLOC: the indices left out, named.
        let mut skipped = Vec::new();
        // ALLOC: the names this state holds, as above.
        let mut kept: BTreeMap<&str, ()> = BTreeMap::new();
        for view in views.iter() {
            if let Record::Failed { why, .. } = &view.record {
                skipped.push(Skipped {
                    name: view.name.clone(),
                    why: format!("its settings record: {why}"),
                });
                continue;
            }
            let source = Source::of(view);
            if applied
                .sources
                .get(&view.name)
                .is_some_and(|(_, held)| *held == source)
            {
                kept.insert(&view.name, ());
                continue;
            }
            match self.describe(view) {
                Ok((key, bytes)) => {
                    kept.insert(&view.name, ());
                    writes.push((key.clone(), Some(bytes)));
                    changed.push(view.name.clone());
                    applied.sources.insert(view.name.clone(), (key, source));
                }
                Err(why) => skipped.push(Skipped {
                    name: view.name.clone(),
                    why,
                }),
            }
        }
        let gone: Vec<String> = applied
            .sources
            .keys()
            .filter(|name| !kept.contains_key(name.as_str()))
            .cloned()
            .collect();
        for name in gone {
            if let Some((key, _)) = applied.sources.remove(&name) {
                writes.push((key, None));
                changed.push(name);
            }
        }
        for name in changed {
            let index = oss_format::stripe_of(&name);
            if let Some(stripe) = applied.stripes.get_mut(index) {
                stripe.generation = stripe.generation.saturating_add(1);
                stripe.entries.push_back((stripe.generation, name));
                while stripe.entries.len() > KEPT {
                    stripe.entries.pop_front();
                }
                if let Some(written) = self.stripe(index, stripe) {
                    writes.push(written);
                }
            }
        }
        let mut registers = self
            .registers
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for (key, bytes) in writes {
            match bytes {
                Some(bytes) => {
                    applied.last = applied.last.saturating_add(1);
                    registers.insert(
                        key,
                        Held {
                            generation: applied.last,
                            bytes: bytes.into(),
                        },
                    );
                }
                None => {
                    registers.remove(&key);
                }
            }
        }
        skipped
    }

    /// `view`'s register key and descriptor bytes.
    fn describe(&self, view: &IndexView) -> Result<(String, Vec<u8>), String> {
        let key = oss_format::descriptor_key(&self.base, &view.name).map_err(|e| e.to_string())?;
        let settings = settings_json(view);
        let number = |name: &str| view.settings.get(name).and_then(|v| v.parse().ok());
        let record = IndexRecord {
            name: view.name.as_str().into(),
            uuid: view.uuid.as_str().into(),
            number_of_shards: view.shards,
            mapping: Some(view.mapping.json.as_ref().into()),
            mapping_version: view.mapping_version,
            settings_version: view.settings_version,
            created_at_millis: number(CREATED).unwrap_or(0),
            created_version_id: number(CREATED_VERSION)
                .and_then(|v: i64| i32::try_from(v).ok())
                .unwrap_or(0),
            aliased_by: Vec::new(),
            unit_layout: None,
            bucket: None,
            settings: &settings,
            format: match view.storage {
                Storage::Hybrid => PLAIN_FORMAT,
                Storage::Ebs => EBS_FORMAT,
            },
        };
        let guess = view
            .mapping
            .json
            .len()
            .saturating_add(settings.len())
            .saturating_add(view.name.len().saturating_mul(2))
            .saturating_add(DESCRIPTOR_SLACK)
            .min(MAX_DESCRIPTOR);
        // ALLOC: one descriptor an index whose metadata moved, sized to it.
        let mut buf = vec![0u8; guess];
        let len = match record.write(&mut buf) {
            Ok(len) => len,
            Err(FormatError::TooLarge { .. }) if guess < MAX_DESCRIPTOR => {
                // ALLOC: at most a register, for a descriptor past the guess.
                buf = vec![0u8; MAX_DESCRIPTOR];
                record.write(&mut buf).map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        buf.truncate(len);
        Ok((key, buf))
    }

    /// Stripe `index`'s register key and bytes, or `None` (logged) when the
    /// base cannot name it.
    fn stripe(&self, index: usize, stripe: &Stripe) -> Option<(String, Option<Vec<u8>>)> {
        let key = match oss_format::change_stripe_key(&self.base, index) {
            Ok(key) => key,
            Err(e) => {
                oss_obs::warn!(
                    "a change stripe cannot be named",
                    error = e.to_string().as_str()
                );
                return None;
            }
        };
        let value = ChangeStripe {
            epoch: 0,
            generation: stripe.generation,
            // ALLOC: at most KEPT borrowed entries a stripe that changed.
            entries: stripe
                .entries
                .iter()
                .map(|(generation, name)| StripeEntry {
                    generation: *generation,
                    pending: false,
                    name,
                })
                .collect(),
        };
        let size = stripe.entries.iter().fold(STRIPE_HEAD, |size, (_, name)| {
            size.saturating_add(name.len()).saturating_add(24)
        });
        // ALLOC: one stripe a stripe that changed, sized to its entries.
        let mut buf = vec![0u8; size];
        match value.write(&mut buf) {
            Ok(len) => {
                buf.truncate(len);
                Some((key, Some(buf)))
            }
            Err(e) => {
                oss_obs::warn!(
                    "a change stripe cannot be written",
                    error = e.to_string().as_str()
                );
                None
            }
        }
    }

    fn read_registers(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, Held>> {
        self.registers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// `view`'s settings as one flat JSON object: the stock settings of the
/// applied state, then its serverless ones, split settings left out; the
/// routing shard count stock routes ids by, under both keys a serverless
/// create writes; and the serverless closed flag for a closed index.
fn settings_json(view: &IndexView) -> Vec<u8> {
    // ALLOC: one settings object an index whose metadata moved.
    let mut map = serde_json::Map::new();
    for (key, value) in view.settings.stock().0.iter() {
        if key.starts_with(LEFT_OUT) {
            continue;
        }
        let value = match value {
            SettingValue::Null => continue,
            SettingValue::String(s) => serde_json::Value::String(s.clone()),
            SettingValue::List(items) => serde_json::Value::Array(
                items
                    .iter()
                    .map(|s| serde_json::Value::String(s.clone()))
                    .collect(),
            ),
        };
        map.insert(key.clone(), value);
    }
    for (key, value) in view.settings.serverless() {
        if !key.starts_with(LEFT_OUT) {
            map.insert(key.to_owned(), serde_json::Value::String(value.to_owned()));
        }
    }
    if view.shards > 1 {
        let routing = serde_json::Value::String(view.routing_shards.to_string());
        map.insert(ROUTING_SHARDS.to_owned(), routing.clone());
        map.insert(SHARED_ROUTING_SHARDS.to_owned(), routing);
    }
    if view.open {
        map.remove(CLOSED_KEY);
    } else {
        map.insert(
            CLOSED_KEY.to_owned(),
            serde_json::Value::String("true".to_owned()),
        );
    }
    serde_json::to_vec(&map).unwrap_or_else(|_| b"{}".to_vec())
}

/// Why every write is refused.
const READ_ONLY: &str = "a stock member's index metadata comes from the applied cluster state";

impl StateStore for Projection {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let registers = self.read_registers();
        let Some(held) = registers.get(key) else {
            return Ok(None);
        };
        let Some(front) = buf.get_mut(..held.bytes.len()) else {
            return Err(BlobError::InvalidArgument(
                "the buffer is smaller than the descriptor",
            ));
        };
        front.copy_from_slice(&held.bytes);
        Ok(Some(RegisterRead {
            generation: held.generation,
            len: held.bytes.len(),
        }))
    }

    fn swap(&self, key: &str, _: u64, _: &[u8]) -> BlobResult<SwapOutcome> {
        refused(key)
    }

    fn create(&self, key: &str, _: &[u8]) -> BlobResult<SwapOutcome> {
        refused(key)
    }

    fn delete(&self, key: &str, _: u64) -> BlobResult<bool> {
        refused(key)
    }

    // LIST: in memory, over the applied state's serverless indices; no
    // request reaches any store.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        let registers = self.read_registers();
        let mut matching = registers
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .filter(|(key, _)| start_after.is_none_or(|after| key.as_str() > after));
        let mut keys: usize = 0;
        for (key, held) in matching.by_ref().take(max_keys) {
            // The register's stored length, as a listing reports it: its
            // generation's 8 bytes and its value.
            let stored = u64::try_from(held.bytes.len())
                .unwrap_or(u64::MAX)
                .saturating_add(8);
            visit(key, stored);
            keys = keys.saturating_add(1);
        }
        Ok(ListPage {
            keys,
            truncated: matching.next().is_some(),
        })
    }
}

fn refused<T>(key: &str) -> BlobResult<T> {
    oss_obs::warn!(
        "index metadata write refused on a stock member",
        key = key,
        why = READ_ONLY
    );
    Err(BlobError::Denied)
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
