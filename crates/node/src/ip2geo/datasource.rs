//! What a datasource is configured as: where its manifest is and how often
//! it is refreshed, in one register beside its table's marker.
//!
//! A deployment holds at most [`MAX_DATASOURCES`]; counting them lists the
//! registers' prefix, paid only when a new name is created or the names are
//! asked for, never on a read or a lookup. The registers are in the node's
//! plugin state store.

use std::sync::Arc;

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, SwapOutcome};
use serde_json::{Value, json};

use super::store::check_segment;
use super::{StoreError, TableError};

/// The stock GeoLite2 City manifest, the endpoint of a datasource that names
/// none.
pub const DEFAULT_ENDPOINT: &str =
    "https://geoip.maps.opensearch.org/v1/geolite2-city/manifest.json";

/// The most datasources one deployment holds.
pub const MAX_DATASOURCES: usize = 10;

/// The longest endpoint, in bytes.
const MAX_ENDPOINT: usize = 2048;

/// The longest refresh interval, in days.
const MAX_INTERVAL_DAYS: u64 = 3650;

/// Keys a page of [`Datasources::names`] asks for: every register of one
/// more than the most datasources (a definition, a marker and a retired list
/// each).
const NAMES_PAGE: usize = 3 * (MAX_DATASOURCES + 1);

/// The longest register value of a definition.
const VALUE_BYTES: usize = 8 * 1024;

/// How a datasource is configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    /// The manifest's URL.
    pub endpoint: String,
    /// Days between refreshes, 1 to 3650.
    pub update_interval_in_days: u64,
}

impl Default for Definition {
    fn default() -> Self {
        Self {
            // ALLOC: one short string.
            endpoint: DEFAULT_ENDPOINT.to_owned(),
            update_interval_in_days: 3,
        }
    }
}

impl Definition {
    fn check(&self) -> Result<(), String> {
        let scheme = self.endpoint.starts_with("https://") || self.endpoint.starts_with("http://");
        if !scheme || self.endpoint.len() > MAX_ENDPOINT {
            return Err(format!(
                "an endpoint is an http or https URL of at most {MAX_ENDPOINT} bytes"
            ));
        }
        if !(1..=MAX_INTERVAL_DAYS).contains(&self.update_interval_in_days) {
            return Err(format!(
                "update_interval_in_days is 1 to {MAX_INTERVAL_DAYS}"
            ));
        }
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        json!({
            "endpoint": self.endpoint,
            "update_interval_in_days": self.update_interval_in_days,
        })
        .to_string()
        .into_bytes()
    }

    fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let damaged = || {
            StoreError::Table(TableError::Corrupt(
                "a datasource definition is damaged".into(),
            ))
        };
        let v: Value = serde_json::from_slice(bytes).map_err(|_| damaged())?;
        let def = Self {
            endpoint: v
                .get("endpoint")
                .and_then(Value::as_str)
                .ok_or_else(damaged)?
                .to_owned(),
            update_interval_in_days: v
                .get("update_interval_in_days")
                .and_then(Value::as_u64)
                .ok_or_else(damaged)?,
        };
        def.check().map_err(|_| damaged())?;
        Ok(def)
    }
}

/// Why a definition was not stored.
#[derive(Debug)]
pub enum PutError {
    /// A name or definition that is not valid.
    Invalid(String),
    /// The deployment already holds this many.
    Limit(usize),
    /// The object store failed, or another change won.
    Store(StoreError),
}

impl std::fmt::Display for PutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(why) => f.write_str(why),
            Self::Limit(n) => write!(f, "a deployment holds at most {n} datasources"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PutError {}

/// The datasource definitions of one deployment.
pub struct Datasources {
    base: String,
    tables: super::TableStore,
}

impl Datasources {
    /// The definitions under `base`, which is empty or ends in `/`.
    ///
    /// # Errors
    ///
    /// A base that is not empty and does not end in `/`.
    pub fn new(store: &Arc<dyn BlobStore>, base: &str) -> Result<Self, StoreError> {
        Ok(Self {
            // ALLOC: one copy of the base, once.
            base: base.to_owned(),
            tables: super::TableStore::new(store, base)?,
        })
    }

    /// The same definitions with their registers, and their tables', in
    /// `state`.
    #[must_use]
    pub fn with_state(self, state: Arc<dyn StateStore>) -> Self {
        Self {
            tables: self.tables.with_state(state),
            ..self
        }
    }

    fn state(&self) -> &dyn StateStore {
        self.tables.state.as_ref()
    }

    fn prefix(&self) -> String {
        // ALLOC: one key.
        format!("{}geospatial/ip2geo/", self.base)
    }

    fn key(&self, name: &str) -> String {
        // ALLOC: one key.
        format!("{}{name}/datasource", self.prefix())
    }

    /// The names of the datasources, at most one more than [`MAX_DATASOURCES`].
    ///
    /// A state store holding only registers answers in one page. One that
    /// keeps them in the bucket lists the tables' objects too, which share the
    /// prefix: each further page starts past every key of the last name seen,
    /// so it costs at most one LIST a datasource, plus one that finds the end.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn names(&self) -> Result<Vec<String>, StoreError> {
        let prefix = self.prefix();
        // ALLOC: one name a datasource, at most MAX_DATASOURCES + 1.
        let mut names: Vec<String> = Vec::with_capacity(MAX_DATASOURCES.saturating_add(1));
        let mut after: Option<String> = None;
        while names.len() <= MAX_DATASOURCES {
            let seen = names.len();
            // Paid by a create of a new name and by an explicit list, never by
            // a lookup.
            let state = self.state();
            // LIST: at most NAMES_PAGE keys, one page a datasource at most.
            let page = state.list(&prefix, after.as_deref(), NAMES_PAGE, &mut |key, _| {
                let rest = key.strip_prefix(prefix.as_str()).unwrap_or(key);
                let name = rest.split('/').next().unwrap_or(rest);
                // Keys come in byte order, so a name's keys are adjacent.
                let new = names.last().map(String::as_str) != Some(name);
                if new && names.len() <= MAX_DATASOURCES {
                    // ALLOC: one name, counted above.
                    names.push(name.to_owned());
                }
            })?;
            let Some(last) = names
                .last()
                .filter(|_| page.truncated && names.len() > seen)
            else {
                break;
            };
            // Every page after the first starts at a new name, so a page that
            // found none ends the walk. '0' is the byte after '/': the next
            // page starts past every key under `last/`.
            // ALLOC: one key a page.
            after = Some(format!("{prefix}{last}0"));
        }
        Ok(names)
    }

    /// Reads a definition: one GET.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a store failure or a damaged definition.
    pub fn get(&self, name: &str) -> Result<Option<Definition>, StoreError> {
        check_segment(name, "name")?;
        // ALLOC: the read buffer, 8 KiB.
        let mut buf = vec![0u8; VALUE_BYTES];
        let Some(read) = self.state().read(&self.key(name), &mut buf)? else {
            return Ok(None);
        };
        Definition::decode(buf.get(..read.len).unwrap_or_default()).map(Some)
    }

    /// Stores a definition: true when the datasource is new, false when it
    /// was changed.
    ///
    /// # Errors
    ///
    /// An invalid name or definition, a deployment already at its most, a
    /// store failure, or a change that lost to another.
    pub fn put(&self, name: &str, def: &Definition) -> Result<bool, PutError> {
        check_segment(name, "name").map_err(|e| PutError::Invalid(e.to_string()))?;
        def.check().map_err(PutError::Invalid)?;
        let key = self.key(name);
        // ALLOC: the read buffer, 8 KiB.
        let mut buf = vec![0u8; VALUE_BYTES];
        let existing = self
            .state()
            .read(&key, &mut buf)
            .map_err(|e| PutError::Store(e.into()))?;
        let outcome = match existing {
            Some(read) => self.state().swap(&key, read.generation, &def.encode()),
            None => {
                let held = self.names().map_err(PutError::Store)?;
                if held.len() >= MAX_DATASOURCES && !held.iter().any(|n| n == name) {
                    return Err(PutError::Limit(MAX_DATASOURCES));
                }
                self.state().create(&key, &def.encode())
            }
        }
        .map_err(|e| PutError::Store(e.into()))?;
        match outcome {
            SwapOutcome::Applied(_) => Ok(existing.is_none()),
            SwapOutcome::Conflict(_) => Err(PutError::Store(StoreError::Conflict)),
        }
    }

    /// Deletes a datasource's definition and its table's marker: true when it
    /// had a definition. The table's objects stay for the reclaim.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a store failure, or a change that lost to
    /// another.
    pub fn delete(&self, name: &str) -> Result<bool, StoreError> {
        check_segment(name, "name")?;
        let key = self.key(name);
        // ALLOC: the read buffer, 8 KiB.
        let mut buf = vec![0u8; VALUE_BYTES];
        let Some(read) = self.state().read(&key, &mut buf)? else {
            return Ok(false);
        };
        // The marker goes first: a definition with no table is a datasource
        // to refresh, a table with no definition would be one nobody owns.
        self.tables.forget(name)?;
        if self.state().delete(&key, read.generation)? {
            Ok(true)
        } else {
            Err(StoreError::Conflict)
        }
    }
}
