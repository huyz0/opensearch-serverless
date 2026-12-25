//! One serverless index of a stock cluster as the serverless engines need
//! it, built from its `IndexMetadata` in the applied state.

use std::sync::Arc;

use oss_stock_cluster_state::metadata::index::IndexMetadata;

use super::mapping::{self, IndexMapping};
use super::marker::{RECORD_KEY, Storage, mode_setting};
use super::settings::{IndexSettings, ServerlessSettings};

/// The stock setting holding an index's UUID.
pub(crate) const UUID_KEY: &str = "index.uuid";
const SHARDS_KEY: &str = "index.number_of_shards";
const REPLICAS_KEY: &str = "index.number_of_replicas";
const AUTO_EXPAND_KEY: &str = "index.auto_expand_replicas";

/// An index's bucket record, as last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Record {
    /// The index names none ([`RECORD_KEY`] unset, as for an index created
    /// through a Java node): its serverless settings are its mode only.
    None,
    /// The record `id`, read.
    Found(String),
    /// The record `id` could not be read: missing, refused or the store
    /// failing. The index serves no serverless setting until a refresh or
    /// a new id reads one; a shard should not open on it.
    Failed {
        /// The record's id.
        id: String,
        /// Why, named.
        why: String,
    },
}

impl Record {
    /// The id the record was read under.
    pub(crate) fn id(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Found(id) | Self::Failed { id, .. } => Some(id),
        }
    }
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
    /// The routing shard count the manager routes ids by: stock keeps it
    /// on the index metadata, not in its settings.
    pub(crate) routing_shards: u32,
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
    /// Its bucket record, as last read.
    pub(crate) record: Record,
}

/// What a view is built from besides the index's metadata.
pub(super) struct Build<'a> {
    pub(super) storage: Storage,
    /// The view of the same index (same UUID) before, whose parts are kept
    /// where their versions did not move.
    pub(super) before: Option<&'a IndexView>,
    /// The record [`RECORD_KEY`] names, read by the caller when the id is
    /// new to this view: `None` when there was nothing to read.
    pub(super) read: Option<&'a Result<Option<ServerlessSettings>, String>>,
}

impl IndexView {
    /// The view of `index`: its mapping parsed only when its mapping
    /// version moved, its record taken from `build.read` when its id is
    /// new, else kept.
    ///
    /// # Errors
    ///
    /// A missing or malformed UUID, shard or replica count, primary term
    /// or mapping, each named. A record that cannot be read is not an
    /// error: the view carries [`Record::Failed`].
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
        let stock = match before {
            Some(b) if b.settings_version == index.settings_version => {
                Arc::clone(b.settings.stock_arc())
            }
            // ALLOC: one index's stock settings, once its settings version moves.
            _ => Arc::new(index.settings.clone()),
        };
        let (record, held) = record_of(index, before, build.read, build.storage);
        Ok(Self {
            name: index.name.clone(),
            uuid: uuid.to_owned(),
            storage: build.storage,
            version: index.version,
            mapping_version: index.mapping_version,
            settings_version: index.settings_version,
            open: index.state == 0,
            shards,
            routing_shards: u32::try_from(index.routing_num_shards)
                .map_err(|_| format!("routing shards [{}]", index.routing_num_shards))?,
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
            settings: IndexSettings::new(stock, held, build.storage),
            record,
        })
    }

    /// This view with the record `id` read again by a refresh.
    pub(super) fn with_read(&self, read: &Result<Option<ServerlessSettings>, String>) -> Self {
        let mut view = self.clone();
        let Some(id) = self.record.id() else {
            return view;
        };
        let (record, held) = settle(id, read, self.storage);
        view.settings =
            IndexSettings::new(Arc::clone(self.settings.stock_arc()), held, self.storage);
        view.record = record;
        view
    }
}

/// The id of the record `index` names, if any.
pub(super) fn record_id(index: &IndexMetadata) -> Option<&str> {
    index.settings.get(RECORD_KEY)
}

/// Whether `index` names a record `before` has not read.
pub(super) fn needs_read<'a>(
    index: &'a IndexMetadata,
    before: Option<&IndexView>,
) -> Option<&'a str> {
    let id = record_id(index)?;
    (before.and_then(|b| b.record.id()) != Some(id)).then_some(id)
}

fn record_of(
    index: &IndexMetadata,
    before: Option<&IndexView>,
    read: Option<&Result<Option<ServerlessSettings>, String>>,
    storage: Storage,
) -> (Record, Arc<ServerlessSettings>) {
    let Some(id) = record_id(index) else {
        return (Record::None, Arc::default());
    };
    match (before, read) {
        (Some(b), _) if b.record.id() == Some(id) => {
            (b.record.clone(), Arc::clone(b.settings.record()))
        }
        (_, Some(read)) => settle(id, read, storage),
        (_, None) => (
            Record::Failed {
                id: id.to_owned(),
                why: "not read".to_owned(),
            },
            Arc::default(),
        ),
    }
}

/// The record `id` as `read` found it: a missing record, or one naming
/// another mode than the marker, is a failure.
fn settle(
    id: &str,
    read: &Result<Option<ServerlessSettings>, String>,
    storage: Storage,
) -> (Record, Arc<ServerlessSettings>) {
    let failed = |why: String| {
        (
            Record::Failed {
                id: id.to_owned(),
                why,
            },
            Arc::default(),
        )
    };
    match read {
        Err(why) => failed(why.clone()),
        Ok(None) => failed(format!("record [{id}] is not in the bucket")),
        Ok(Some(record)) => match check_mode(record, storage) {
            Err(why) => failed(why),
            Ok(()) => (Record::Found(id.to_owned()), Arc::new(record.clone())),
        },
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
