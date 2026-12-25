//! One serverless index of a stock cluster as the serverless engines need
//! it, built from its `IndexMetadata` in the applied state.

use std::sync::Arc;

use oss_stock_cluster_state::metadata::index::IndexMetadata;

use super::mapping::{self, IndexMapping};
use super::marker::{Storage, mode_setting};
use super::settings::{IndexSettings, RecordStore, ServerlessSettings};

/// The stock setting holding an index's UUID.
pub(crate) const UUID_KEY: &str = "index.uuid";
const SHARDS_KEY: &str = "index.number_of_shards";
const REPLICAS_KEY: &str = "index.number_of_replicas";
const AUTO_EXPAND_KEY: &str = "index.auto_expand_replicas";

/// Whether an index's bucket record was found when it was last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Record {
    /// Read and found.
    Found,
    /// Read and absent: the index has only its storage mode, until a
    /// refresh finds the record its creator writes.
    Missing,
}

/// A serverless index of a stock cluster.
#[derive(Debug, Clone)]
pub(crate) struct IndexView {
    /// Its name.
    pub(crate) name: String,
    /// Its UUID, part of every shard's storage path.
    pub(crate) uuid: String,
    /// Its storage mode, from its marker.
    pub(crate) storage: Storage,
    /// `IndexMetadata.version` it was built from.
    pub(crate) version: i64,
    /// Its mapping version.
    pub(crate) mapping_version: i64,
    /// Its settings version.
    pub(crate) settings_version: i64,
    /// Whether it is open.
    pub(crate) open: bool,
    /// Its shard count.
    pub(crate) shards: u32,
    /// `index.number_of_replicas`.
    pub(crate) replicas: u32,
    /// `index.auto_expand_replicas`, when set.
    pub(crate) auto_expand_replicas: Option<String>,
    /// Primary terms, by shard number.
    pub(crate) primary_terms: Vec<i64>,
    /// In-sync allocation ids, by shard number.
    pub(crate) in_sync: Vec<Vec<String>>,
    /// Its mapping.
    pub(crate) mapping: IndexMapping,
    /// Its settings, stock and serverless.
    pub(crate) settings: IndexSettings,
    /// Whether its bucket record was found.
    pub(crate) record: Record,
}

/// What a view is built from besides the index's metadata.
pub(super) struct Build<'a> {
    pub(super) storage: Storage,
    /// The view of the same index (same UUID) before, whose parts are kept
    /// where their versions did not move.
    pub(super) before: Option<&'a IndexView>,
    pub(super) records: &'a dyn RecordStore,
}

impl IndexView {
    /// The view of `index`: its bucket record is read only when it is new
    /// to this node or its settings version moved, its mapping parsed only
    /// when its mapping version moved.
    ///
    /// # Errors
    ///
    /// A missing or malformed UUID, shard or replica count, primary term,
    /// mapping or bucket record, each named.
    pub(super) fn build(index: &IndexMetadata, build: &Build<'_>) -> Result<Self, String> {
        let uuid = index
            .settings
            .get(UUID_KEY)
            .ok_or_else(|| format!("no [{UUID_KEY}]"))?;
        let before = build.before.filter(|b| b.uuid == uuid);
        let shards = number(index, SHARDS_KEY)?;
        if shards == 0 {
            return Err(format!("[{SHARDS_KEY}] is 0"));
        }
        let replicas = number(index, REPLICAS_KEY)?;
        let mapping = match before {
            Some(b) if b.mapping_version == index.mapping_version => b.mapping.clone(),
            _ => mapping::read(index)?,
        };
        let (stock, record, found) = match before {
            Some(b) if b.settings_version == index.settings_version => (
                Arc::clone(b.settings.stock_arc()),
                Arc::clone(b.settings.record()),
                b.record,
            ),
            _ => {
                let (record, found) = match build.records.read(uuid)? {
                    Some(record) => (record, Record::Found),
                    None => (ServerlessSettings::default(), Record::Missing),
                };
                check_mode(&record, build.storage)?;
                (Arc::new(index.settings.clone()), Arc::new(record), found)
            }
        };
        Ok(Self {
            name: index.name.clone(),
            uuid: uuid.to_owned(),
            storage: build.storage,
            version: index.version,
            mapping_version: index.mapping_version,
            settings_version: index.settings_version,
            open: index.state == 0,
            shards,
            replicas,
            auto_expand_replicas: index.settings.get(AUTO_EXPAND_KEY).map(str::to_owned),
            primary_terms: by_shard(
                shards,
                |s| index.primary_terms.get(&s).copied(),
                "primary term",
            )?,
            in_sync: by_shard(
                shards,
                |s| {
                    Some(
                        index
                            .in_sync_allocation_ids
                            .get(&s)
                            .map(|ids| ids.as_slice().to_vec())
                            .unwrap_or_default(),
                    )
                },
                "in-sync ids",
            )?,
            mapping,
            settings: IndexSettings::new(stock, record, build.storage),
            record: found,
        })
    }

    /// This view with `record`, read again by a refresh.
    pub(super) fn with_record(&self, record: Option<ServerlessSettings>) -> Result<Self, String> {
        let (record, found) = match record {
            Some(record) => (record, Record::Found),
            None => (ServerlessSettings::default(), Record::Missing),
        };
        check_mode(&record, self.storage)?;
        let mut view = self.clone();
        view.settings = IndexSettings::new(
            Arc::clone(self.settings.stock_arc()),
            Arc::new(record),
            self.storage,
        );
        view.record = found;
        Ok(view)
    }
}

/// A record naming another storage mode than the marker is refused: the
/// marker places the shards, so the two must agree.
fn check_mode(record: &ServerlessSettings, storage: Storage) -> Result<(), String> {
    let (key, mode) = mode_setting(storage);
    match record.get(key) {
        Some(held) if held != mode => Err(format!(
            "its bucket record says [{key}: {held}], its marker [{mode}]"
        )),
        _ => Ok(()),
    }
}

fn number(index: &IndexMetadata, key: &str) -> Result<u32, String> {
    let value = index
        .settings
        .get(key)
        .ok_or_else(|| format!("no [{key}]"))?;
    value
        .parse()
        .map_err(|_| format!("[{key}] is [{value}], not a count"))
}

fn by_shard<T>(
    shards: u32,
    mut of: impl FnMut(i32) -> Option<T>,
    what: &str,
) -> Result<Vec<T>, String> {
    // ALLOC: one entry a shard of one index, once its metadata changes.
    let mut out = Vec::with_capacity(shards as usize);
    for shard in 0..shards {
        let shard = i32::try_from(shard).map_err(|_| format!("shard {shard} out of range"))?;
        out.push(of(shard).ok_or_else(|| format!("no {what} for shard {shard}"))?);
    }
    Ok(out)
}
