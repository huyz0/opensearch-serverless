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

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::state::StateStore;
use oss_blob::store::ListPage;
use oss_blob::{BlobError, BlobResult};
use oss_format::{EBS_FORMAT, IndexRecord, PLAIN_FORMAT};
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

/// One projected register.
#[derive(Debug, Clone)]
struct Projected {
    generation: u64,
    uuid: String,
    bytes: Arc<[u8]>,
}

/// The registers projected, by key.
#[derive(Debug, Default)]
struct Registers {
    by_key: BTreeMap<String, Projected>,
    /// The last generation handed out.
    last: u64,
}

/// A read-only catalog home over the applied state's serverless indices.
#[derive(Debug)]
pub(crate) struct Projection {
    base: String,
    registers: RwLock<Registers>,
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
    /// A projection holding nothing, for a deployment under `base`.
    pub(crate) fn new(base: &str) -> Self {
        Self {
            // ALLOC: the base, once.
            base: base.to_owned(),
            registers: RwLock::default(),
        }
    }

    /// Projects `views`, the serverless indices of an applied state: each
    /// index's register is rewritten when its descriptor changed and
    /// dropped when the index is gone. An index whose bucket record could
    /// not be read is left out, so no copy of it opens; so is one whose
    /// descriptor cannot be written, named in the answer.
    pub(crate) fn apply(&self, views: &Views) -> Vec<Skipped> {
        // ALLOC: one entry a serverless index, bounded by the applied state.
        let mut next: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
        // ALLOC: the indices left out, named.
        let mut skipped = Vec::new();
        for view in views.iter() {
            let built = match &view.record {
                Record::Failed { why, .. } => Err(format!("its settings record: {why}")),
                Record::None | Record::Found(_) => self.describe(view),
            };
            match built {
                Ok(entry) => {
                    next.insert(entry.0, (view.uuid.clone(), entry.1));
                }
                Err(why) => skipped.push(Skipped {
                    name: view.name.clone(),
                    why,
                }),
            }
        }
        let mut registers = self
            .registers
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        registers.by_key.retain(|key, _| next.contains_key(key));
        for (key, (uuid, bytes)) in next {
            let same = registers
                .by_key
                .get(&key)
                .is_some_and(|held| held.uuid == uuid && *held.bytes == *bytes);
            if same {
                continue;
            }
            registers.last = registers.last.saturating_add(1);
            let generation = registers.last;
            registers.by_key.insert(
                key,
                Projected {
                    generation,
                    uuid,
                    bytes: bytes.into(),
                },
            );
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
        // ALLOC: one descriptor an index whose metadata moved, at most a register.
        let mut buf = vec![0u8; MAX_DESCRIPTOR];
        let len = record.write(&mut buf).map_err(|e| e.to_string())?;
        buf.truncate(len);
        Ok((key, buf))
    }

    fn read_registers(&self) -> std::sync::RwLockReadGuard<'_, Registers> {
        self.registers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// `view`'s settings as one flat JSON object: the stock settings of the
/// applied state, then its serverless ones, split settings left out.
fn settings_json(view: &IndexView) -> Vec<u8> {
    // ALLOC: one settings object an index whose metadata moved.
    let mut map = serde_json::Map::new();
    for (key, value) in view.settings.stock().0.iter() {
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
    serde_json::to_vec(&map).unwrap_or_else(|_| b"{}".to_vec())
}

/// Why every write is refused.
const READ_ONLY: &str = "a stock member's index metadata comes from the applied cluster state";

impl StateStore for Projection {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let registers = self.read_registers();
        let Some(held) = registers.by_key.get(key) else {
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
            .by_key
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
