//! The stock catalog (ADR 0218, "Catalog"): from each applied stock
//! cluster state, the view of every serverless (`hybrid` or `ebs`) index
//! the serverless engines need, built and kept on the follower's thread
//! and read by any thread (spec `docs/specs/stock-catalog`).
//!
//! An index is serverless when its settings carry a storage marker
//! ([`marker`]). The serverless catalog never reads the marker: only this
//! one maps it to a storage mode. A marker removed or changed on an index
//! this node holds as serverless is refused by name, and the index keeps
//! its mode: it never becomes "now stock".
//!
//! Cost: a state whose metadata version did not move is not looked at. An
//! index's `index.serverless.*` settings are a bucket record its writer
//! names in the stock setting [`marker::RECORD_KEY`]; a record is read
//! only when an index names an id its view has not read (first seen, or a
//! new record written), so an idle index, a mapping change, a replica
//! change and an index created through a Java node (no record) make no
//! request, and a publication changing one record reads one. The reads of
//! one state run together, not one after another.

pub(crate) mod mapping;
pub(crate) mod marker;
pub(crate) mod settings;
pub(crate) mod view;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use oss_stock_cluster_state::ClusterState;

use marker::{MarkerError, Storage};
use settings::{RecordStore, ServerlessSettings};
use view::IndexView;

/// Every serverless index of the applied state.
#[derive(Debug, Default)]
pub(crate) struct Views {
    by_name: BTreeMap<String, Arc<IndexView>>,
    by_uuid: BTreeMap<String, String>,
}

impl Views {
    /// The serverless index named `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&Arc<IndexView>> {
        self.by_name.get(name)
    }

    /// The serverless index whose UUID is `uuid`.
    pub(crate) fn by_uuid(&self, uuid: &str) -> Option<&Arc<IndexView>> {
        self.by_uuid
            .get(uuid)
            .and_then(|name| self.by_name.get(name))
    }

    /// Every serverless index, by name.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Arc<IndexView>> {
        self.by_name.values()
    }

    /// How many serverless indices there are.
    pub(crate) fn len(&self) -> usize {
        self.by_name.len()
    }

    fn insert(&mut self, view: Arc<IndexView>) {
        self.by_uuid.insert(view.uuid.clone(), view.name.clone());
        self.by_name.insert(view.name.clone(), view);
    }
}

/// A serverless index this node could not take from a state, named. The
/// index keeps the view it had, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CatalogError {
    /// Its marker is malformed.
    Marker {
        /// The index.
        index: String,
        /// Why.
        why: MarkerError,
    },
    /// The marker of a serverless index was removed.
    MarkerRemoved {
        /// The index.
        index: String,
        /// The mode it keeps.
        storage: Storage,
    },
    /// The marker of a serverless index names another mode.
    MarkerChanged {
        /// The index.
        index: String,
        /// The mode it keeps.
        storage: Storage,
        /// The mode the marker names now.
        marked: Storage,
    },
    /// Its view could not be built.
    View {
        /// The index.
        index: String,
        /// Why.
        why: String,
    },
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Marker { index, why } => write!(f, "index [{index}]: {why}"),
            Self::MarkerRemoved { index, storage } => write!(
                f,
                "index [{index}] is {}, but [{}] was removed: a serverless index never becomes stock by losing its marker; it stays {}",
                storage.name(),
                storage.marker(),
                storage.name()
            ),
            Self::MarkerChanged {
                index,
                storage,
                marked,
            } => write!(
                f,
                "index [{index}] is {}, but its marker now names {}: a storage mode is not changed by a settings update; it stays {}",
                storage.name(),
                marked.name(),
                storage.name()
            ),
            Self::View { index, why } => write!(f, "index [{index}]: {why}"),
        }
    }
}

/// What applying a state changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Applied {
    /// Serverless indices whose view was built or rebuilt, by name.
    pub(crate) changed: Vec<String>,
    /// Serverless indices no longer in the state, as (name, UUID): an index
    /// deleted and created again under its name is one of them.
    pub(crate) removed: Vec<(String, String)>,
    /// Indices refused, each named.
    pub(crate) failures: Vec<CatalogError>,
}

/// How many record reads run at once.
const READ_FAN_OUT: usize = 16;

/// The stock catalog of one member: applied on the follower's thread,
/// read from any thread, shared in an `Arc`.
pub(crate) struct Catalog {
    records: Arc<dyn RecordStore>,
    /// The cluster UUID and metadata version last applied, held while a
    /// state is applied or a refreshed record put in, so the two never
    /// race.
    applied: Mutex<Option<(String, i64)>>,
    views: RwLock<Arc<Views>>,
}

impl Catalog {
    /// A catalog that has applied no state, reading bucket records from
    /// `records`.
    pub(crate) fn new(records: Arc<dyn RecordStore>) -> Self {
        Self {
            records,
            applied: Mutex::new(None),
            views: RwLock::default(),
        }
    }

    /// The views of the last applied state: a reader holds them as long as
    /// it likes.
    pub(crate) fn views(&self) -> Arc<Views> {
        Arc::clone(&self.views.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn publish(&self, views: Views) {
        *self.views.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(views);
    }

    /// Takes the serverless indices of `state`.
    pub(crate) fn apply(&self, state: &ClusterState) -> Applied {
        let metadata = &state.metadata;
        let mut last = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        if last.as_ref().is_some_and(|(uuid, version)| {
            *uuid == metadata.cluster_uuid && *version == metadata.version
        }) {
            return Applied::default();
        }
        let views = self.views();
        let mut applied = Applied::default();
        // ALLOC: one entry a serverless index, once a metadata change.
        let mut plans = Vec::new();
        for (name, index) in metadata.indices.iter() {
            let uuid = index.settings.get(view::UUID_KEY);
            let before = views.get(name).filter(|b| Some(b.uuid.as_str()) == uuid);
            let storage = match (marker::marked(&index.settings), before) {
                (Err(why), b) => {
                    applied.failures.push(CatalogError::Marker {
                        index: name.clone(),
                        why,
                    });
                    match b {
                        Some(b) => b.storage,
                        None => continue,
                    }
                }
                (Ok(None), None) => continue,
                (Ok(None), Some(b)) => {
                    applied.failures.push(CatalogError::MarkerRemoved {
                        index: name.clone(),
                        storage: b.storage,
                    });
                    b.storage
                }
                (Ok(Some(marked)), Some(b)) if marked != b.storage => {
                    applied.failures.push(CatalogError::MarkerChanged {
                        index: name.clone(),
                        storage: b.storage,
                        marked,
                    });
                    b.storage
                }
                (Ok(Some(marked)), _) => marked,
            };
            plans.push((index, storage, before));
        }
        // Every record id new to its view, read at once off this lock's
        // readers: a state's reads cost one round, not one each.
        let ids: Vec<&str> = plans
            .iter()
            .filter_map(|(index, _, before)| view::needs_read(index, before.map(AsRef::as_ref)))
            .collect(); // ALLOC: the record ids to read, once a metadata change.
        let reads = self.read_all(&ids);
        let mut next = Views::default();
        for (index, storage, before) in plans {
            if let Some(b) = before.filter(|b| b.version == index.version) {
                next.insert(Arc::clone(b));
                continue;
            }
            let before_view = before.map(AsRef::as_ref);
            let read = view::needs_read(index, before_view)
                .and_then(|id| ids.iter().position(|i| *i == id))
                .map(|i| &reads[i]);
            let build = view::Build {
                storage,
                before: before_view,
                read,
            };
            match IndexView::build(index, &build) {
                Ok(view) => {
                    applied.changed.push(index.name.clone());
                    next.insert(Arc::new(view));
                }
                Err(why) => {
                    applied.failures.push(CatalogError::View {
                        index: index.name.clone(),
                        why,
                    });
                    if let Some(b) = before {
                        next.insert(Arc::clone(b));
                    }
                }
            }
        }
        applied.removed = views
            .iter()
            .filter(|old| !next.by_uuid.contains_key(&old.uuid))
            .map(|old| (old.name.clone(), old.uuid.clone()))
            .collect(); // ALLOC: the serverless indices deleted, once a state.
        *last = Some((metadata.cluster_uuid.clone(), metadata.version));
        self.publish(next);
        applied
    }

    /// Reads the records `ids`, at most [`READ_FAN_OUT`] at once.
    fn read_all(&self, ids: &[&str]) -> Vec<Result<Option<ServerlessSettings>, String>> {
        // ALLOC: one result a record read, once a metadata change.
        let mut reads = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(READ_FAN_OUT) {
            if let [id] = chunk {
                reads.push(self.records.read(id));
                continue;
            }
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|id| scope.spawn(|| self.records.read(id)))
                    .collect(); // ALLOC: one handle a read in flight, at most READ_FAN_OUT.
                for handle in handles {
                    reads.push(
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("the record read panicked".to_owned())),
                    );
                }
            });
        }
        reads
    }

    /// Reads the bucket record of the serverless index `uuid` again, for a
    /// view whose record [`view::Record::Failed`]: one read, made before
    /// the catalog's lock is taken.
    ///
    /// # Errors
    ///
    /// No serverless index has the UUID.
    pub(crate) fn refresh(&self, uuid: &str) -> Result<Arc<IndexView>, CatalogError> {
        let unknown = || CatalogError::View {
            index: uuid.to_owned(),
            why: "no serverless index has this uuid".to_owned(),
        };
        let before = self.views().by_uuid(uuid).cloned().ok_or_else(unknown)?;
        let Some(id) = before.record.id() else {
            return Ok(before);
        };
        let read = self.records.read(id);
        let _applying = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        let views = self.views();
        let current = views.by_uuid(uuid).cloned().ok_or_else(unknown)?;
        if current.record.id() != Some(id) {
            // An apply read a newer record meanwhile.
            return Ok(current);
        }
        let view = Arc::new(current.with_read(&read));
        let mut next = Views::default();
        for other in views.iter() {
            next.insert(Arc::clone(if other.uuid == uuid { &view } else { other }));
        }
        self.publish(next);
        Ok(view)
    }

    /// Writes the record `id` holding `settings`, before the stock create
    /// or settings update that names it ([`marker::RECORD_KEY`]): one
    /// write. A record is never rewritten; a change writes a new id.
    ///
    /// # Errors
    ///
    /// The id cannot name a record, or the write failed.
    pub(crate) fn write_record(
        &self,
        id: &str,
        settings: &ServerlessSettings,
    ) -> Result<(), String> {
        self.records.write(id, settings)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "settings_tests.rs"]
mod settings_tests;
