//! The composite index-settings store of a stock cluster's serverless index
//! (ADR 0218, "Other index settings"): stock keys from the applied state,
//! `index.serverless.*` keys from the index's record in the bucket, since
//! the Java manager refuses them.
//!
//! The record is one small JSON object of flat keys to string values,
//! `{"index.serverless.storage.mode":"hybrid",...}`, at most
//! [`MAX_RECORD_BYTES`], under an id its writer chose and names in the
//! stock setting [`super::marker::RECORD_KEY`]. It is never rewritten: a
//! change is a new record under a new id. It is read with one GET, written
//! with one PUT, before the stock create or settings update that names it.

use std::sync::Arc;

use oss_blob::{BlobError, BlobStore, ByteRange, SliceSource};
use oss_stock_cluster_state::Settings;

use super::marker::{SERVERLESS_PREFIX, Storage, mode_setting};

/// Where the records are, under the cluster's base path.
pub(crate) const RECORDS_PREFIX: &str = "stock-index-settings/";
/// The largest record read or written.
pub(crate) const MAX_RECORD_BYTES: usize = 64 * 1024;
/// The GET and PUT buffer.
const IO_BUF: usize = 16 * 1024;

/// Where an index's `index.serverless.*` settings are kept.
pub(crate) trait RecordStore: Send + Sync {
    /// The record `id`, `None` when there is none: one read.
    ///
    /// # Errors
    ///
    /// The store failing, or a record that is not one.
    fn read(&self, id: &str) -> Result<Option<ServerlessSettings>, String>;

    /// Writes the record `id`: one write.
    ///
    /// # Errors
    ///
    /// The store failing, or settings too large for a record.
    fn write(&self, id: &str, settings: &ServerlessSettings) -> Result<(), String>;
}

/// An index's `index.serverless.*` settings, sorted by key.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ServerlessSettings(Vec<(String, String)>);

impl ServerlessSettings {
    /// Settings from `pairs`, each key under `index.serverless.`.
    ///
    /// # Errors
    ///
    /// A key outside `index.serverless.`, one given twice, or more than a
    /// record holds.
    pub(crate) fn new(mut pairs: Vec<(String, String)>) -> Result<Self, String> {
        pairs.sort();
        for pair in pairs.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(format!("[{}] given twice", pair[0].0));
            }
        }
        if let Some((key, _)) = pairs
            .iter()
            .find(|(k, _)| !k.starts_with(SERVERLESS_PREFIX))
        {
            return Err(format!("[{key}] is not an {SERVERLESS_PREFIX}* setting"));
        }
        let settings = Self(pairs);
        let len = settings.to_json().len();
        if len > MAX_RECORD_BYTES {
            return Err(format!(
                "{len} bytes, more than a record's {MAX_RECORD_BYTES}"
            ));
        }
        Ok(settings)
    }

    /// The value of `key`.
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.0
            .binary_search_by(|(k, _)| k.as_str().cmp(key))
            .ok()
            .map(|i| self.0[i].1.as_str())
    }

    /// Every setting, sorted by key.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// The record's JSON.
    pub(crate) fn to_json(&self) -> Vec<u8> {
        let map: serde_json::Map<String, serde_json::Value> = self
            .0
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect(); // ALLOC: one record, at most MAX_RECORD_BYTES; once a write.
        serde_json::to_vec(&map).unwrap_or_default()
    }

    /// Reads a record's JSON.
    ///
    /// # Errors
    ///
    /// Not an object of string values under `index.serverless.`.
    pub(crate) fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(bytes).map_err(|e| format!("not a settings record: {e}"))?;
        let mut pairs = Vec::with_capacity(map.len()); // ALLOC: one record's keys, bounded by MAX_RECORD_BYTES.
        for (key, value) in map {
            let serde_json::Value::String(value) = value else {
                return Err(format!("[{key}] is not a string"));
            };
            pairs.push((key, value));
        }
        Self::new(pairs)
    }
}

/// An index's settings as a serverless node reads them: the stock keys of
/// the applied state, the serverless ones of its bucket record, and its
/// storage mode, which the record may not hold.
#[derive(Debug, Clone)]
pub(crate) struct IndexSettings {
    stock: Arc<Settings>,
    serverless: Arc<ServerlessSettings>,
    storage: Storage,
}

impl IndexSettings {
    pub(crate) fn new(
        stock: Arc<Settings>,
        serverless: Arc<ServerlessSettings>,
        storage: Storage,
    ) -> Self {
        Self {
            stock,
            serverless,
            storage,
        }
    }

    /// The value of `key`: an `index.serverless.*` key from the bucket
    /// record, any other from the applied state.
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        if !key.starts_with(SERVERLESS_PREFIX) {
            return self.stock.get(key);
        }
        self.serverless.get(key).or_else(|| {
            let (mode_key, mode) = mode_setting(self.storage);
            (key == mode_key).then_some(mode)
        })
    }

    /// The stock settings, as a Java node shows them.
    pub(crate) fn stock(&self) -> &Settings {
        &self.stock
    }

    pub(super) fn stock_arc(&self) -> &Arc<Settings> {
        &self.stock
    }

    /// The serverless settings, the storage mode among them.
    pub(crate) fn serverless(&self) -> impl Iterator<Item = (&str, &str)> {
        let (mode_key, mode) = mode_setting(self.storage);
        let held = self.serverless.get(mode_key).is_some();
        (!held)
            .then_some((mode_key, mode))
            .into_iter()
            .chain(self.serverless.iter())
    }

    /// The bucket record as read.
    pub(crate) fn record(&self) -> &Arc<ServerlessSettings> {
        &self.serverless
    }
}

/// The records in the cluster's bucket.
pub(crate) struct BucketRecords {
    store: Arc<dyn BlobStore>,
    base: String,
}

impl BucketRecords {
    /// Records under `base` (the cluster's base path, empty or ending in
    /// `/`) in `store`.
    pub(crate) fn new(store: Arc<dyn BlobStore>, base: &str) -> Self {
        Self {
            store,
            base: base.to_owned(),
        }
    }

    fn key(&self, id: &str) -> Result<String, String> {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!("[{id}] cannot name a record"));
        }
        // ALLOC: one key, once a read or write.
        Ok(format!("{}{RECORDS_PREFIX}{id}", self.base))
    }
}

impl RecordStore for BucketRecords {
    fn read(&self, id: &str) -> Result<Option<ServerlessSettings>, String> {
        let key = self.key(id)?;
        let mut buf = [0_u8; IO_BUF];
        // ALLOC: one record, at most MAX_RECORD_BYTES; once an index's record id changes.
        let mut body = Vec::new();
        let mut sink = |chunk: &[u8]| {
            if body.len().saturating_add(chunk.len()) > MAX_RECORD_BYTES {
                return Err(BlobError::Corrupt("index settings record too large"));
            }
            body.extend_from_slice(chunk);
            Ok(())
        };
        match self.store.get(&key, ByteRange::Full, &mut buf, &mut sink) {
            Ok(_) => ServerlessSettings::from_json(&body)
                .map(Some)
                .map_err(|e| format!("{key}: {e}")),
            Err(BlobError::NotFound) => Ok(None),
            Err(e) => Err(format!("{key}: {e}")),
        }
    }

    fn write(&self, id: &str, settings: &ServerlessSettings) -> Result<(), String> {
        let key = self.key(id)?;
        let json = settings.to_json();
        if json.len() > MAX_RECORD_BYTES {
            return Err(format!(
                "{key}: {} bytes, more than a record's {MAX_RECORD_BYTES}",
                json.len()
            ));
        }
        let mut buf = [0_u8; IO_BUF];
        self.store
            .put(&key, &mut SliceSource::new(&json), &mut buf)
            .map_err(|e| format!("{key}: {e}"))
    }
}
