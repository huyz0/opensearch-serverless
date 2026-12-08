//! A directory set: users or tenants looked up by name, in a flat set until
//! it would pass 1000 names and in 65,536 shards after
//! ([ADR 0190](../../../docs/adr/0190-sharded-security-directory-sets.md)).
//!
//! A moved set keeps one root register (version, bitmap of shards that held a
//! name, log of recent changes) and one ordinary [`DocSet`] a shard. A node
//! reads the root once an interval and drops cached names only for the shards
//! the log names; every other request is a cache hit or one lookup.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use oss_blob::BlobStore;
use oss_format::{DocKind, Root, directory_root_key, shard_base, shard_of};

use crate::doc_set::{DocSet, Put};
use crate::error::MetaError;

mod migrate;
mod page;
mod write;

pub use page::Page;

/// How long a cached name is used whatever the root says: the backstop for a
/// writer that died between its shard swap and its root swap.
pub const DEFAULT_MAX_AGE_MILLIS: u64 = 5 * 60 * 1000;

/// What a cached name costs besides its bytes.
const ENTRY_OVERHEAD: usize = 96;

struct Entry {
    doc: Option<Arc<[u8]>>,
    at: u64,
    bytes: usize,
}

#[derive(Default)]
struct State {
    moved: bool,
    /// The root version the cache is valid for; 0 before the first read.
    version: i64,
    /// Moves on every local change, so a read begun before it is not cached.
    epoch: u64,
    entries: HashMap<String, Entry>,
    bytes: usize,
}

/// One directory set under a deployment's base.
pub struct Directory {
    store: Arc<dyn BlobStore>,
    base: String,
    kind: DocKind,
    flat: DocSet,
    root_key: String,
    budget: usize,
    max_age: u64,
    state: Mutex<State>,
}

impl Directory {
    /// The set of `kind` under `base`, caching up to `budget_bytes` of names.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that does not end in `/`.
    pub fn new(
        store: Arc<dyn BlobStore>,
        base: &str,
        kind: DocKind,
        budget_bytes: usize,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            flat: DocSet::new(Arc::clone(&store), base, kind)?,
            root_key: directory_root_key(base, kind)?,
            store,
            // ALLOC: one copy of the base, once a set.
            base: base.to_owned(),
            kind,
            budget: budget_bytes,
            max_age: DEFAULT_MAX_AGE_MILLIS,
            state: Mutex::new(State::default()),
        })
    }

    /// Caches a name for at most `millis` whatever the root says.
    #[must_use]
    pub const fn with_max_age(mut self, millis: u64) -> Self {
        self.max_age = millis;
        self
    }

    /// The flat set, for a node still below the cap.
    pub fn flat(&self) -> &DocSet {
        &self.flat
    }

    /// Whether this node knows the set has moved to shards.
    pub fn is_moved(&self) -> bool {
        self.lock().moved
    }

    /// Records that the flat set answered [`MetaError::Moved`].
    pub fn note_moved(&self) {
        self.lock().moved = true;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Drops every cached name: after a change attempted through this node.
    pub fn invalidate(&self) {
        let mut st = self.lock();
        st.entries.clear();
        st.bytes = 0;
        st.version = 0;
        st.epoch = st.epoch.wrapping_add(1);
    }

    fn shard_set(&self, shard: u32) -> Result<DocSet, MetaError> {
        DocSet::new(
            Arc::clone(&self.store),
            &shard_base(&self.base, self.kind, shard)?,
            self.kind,
        )
    }

    fn read_root(&self, buf: &mut [u8]) -> Result<(Root, u64), MetaError> {
        match self.store.read_register(&self.root_key, buf)? {
            // ALLOC: one message, once, on a damaged set.
            None => Err(MetaError::MissingContent("directory root".to_owned())),
            Some(read) => Ok((
                Root::parse(buf.get(..read.len).unwrap_or_default())?,
                read.generation,
            )),
        }
    }

    /// Reads the root (one request) and drops the cached names of the shards
    /// changed since the last read, or all of them when the log no longer
    /// reaches back. Returns the root's version.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the store fails or the root does not fit
    /// `buf` ([`oss_format::MAX_ROOT_BYTES`] suffices); [`MetaError::Format`];
    /// [`MetaError::MissingContent`] for a moved set with no root.
    pub fn refresh(&self, buf: &mut [u8]) -> Result<i64, MetaError> {
        let (root, _) = self.read_root(buf)?;
        let mut st = self.lock();
        st.moved = true;
        if st.version != root.version {
            match (st.version != 0)
                .then(|| root.changed_since(st.version))
                .flatten()
            {
                Some(shards) => {
                    let st = &mut *st;
                    let mut freed = 0usize;
                    st.entries.retain(|name, e| {
                        let keep = !shards.contains(&shard_of(name));
                        if !keep {
                            freed = freed.saturating_add(e.bytes);
                        }
                        keep
                    });
                    st.bytes = st.bytes.saturating_sub(freed);
                }
                None => {
                    st.entries.clear();
                    st.bytes = 0;
                }
            }
            st.version = root.version;
        }
        Ok(root.version)
    }

    /// The cached document `name` (`Some(None)` for a name remembered as
    /// absent), without a request: `None` when it must be read.
    pub fn peek(&self, name: &str, now: u64) -> Option<Option<Arc<[u8]>>> {
        let st = self.lock();
        st.entries
            .get(name)
            .filter(|e| now.checked_sub(e.at).is_some_and(|age| age < self.max_age))
            .map(|e| e.doc.clone())
    }

    /// The document `name` of a moved set: the cache, else the shard's marker
    /// and the document (two requests, one for a name the shard lacks). A
    /// cached name older than the max age is read again. `now` is in
    /// milliseconds from any fixed point.
    ///
    /// # Errors
    ///
    /// As [`DocSet::get`]; [`MetaError::MissingContent`] for a document the
    /// buffer cannot hold.
    pub fn get(
        &self,
        name: &str,
        now: u64,
        marker_buf: &mut [u8],
        body_buf: &mut [u8],
    ) -> Result<Option<Arc<[u8]>>, MetaError> {
        let seen = {
            let st = self.lock();
            if let Some(e) = st.entries.get(name)
                && now.checked_sub(e.at).is_some_and(|age| age < self.max_age)
            {
                return Ok(e.doc.clone());
            }
            (st.version, st.epoch)
        };
        let found = self
            .shard_set(shard_of(name))?
            .get(name, marker_buf, body_buf)?
            // ALLOC: one document, at most the buffer, kept in the cache.
            .map(|len| Arc::<[u8]>::from(body_buf.get(..len).unwrap_or_default()));
        let bytes = ENTRY_OVERHEAD
            .saturating_add(name.len())
            .saturating_add(found.as_ref().map_or(0, |d| d.len()));
        let mut st = self.lock();
        // A change seen while reading may have made what was read old.
        if (st.version, st.epoch) == seen && seen.0 != 0 && bytes <= self.budget {
            while st.bytes.saturating_add(bytes) > self.budget {
                let Some(oldest) = st
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                if let Some(e) = st.entries.remove(&oldest) {
                    st.bytes = st.bytes.saturating_sub(e.bytes);
                }
            }
            let old = st.entries.insert(
                // ALLOC: one name, bounded by the cache budget.
                name.to_owned(),
                Entry {
                    doc: found.clone(),
                    at: now,
                    bytes,
                },
            );
            st.bytes = st
                .bytes
                .saturating_add(bytes)
                .saturating_sub(old.map_or(0, |e| e.bytes));
        }
        Ok(found)
    }

    /// Stores `source` as `name`: in the flat set while it has room, else in
    /// the shards (moving the set first when this put would pass 1000
    /// names). A refused or failed attempt still drops this node's cache.
    ///
    /// # Errors
    ///
    /// As [`DocSet::put_counted`]; [`MetaError::TooManyDocs`] for a name
    /// whose shard holds [`oss_format::SHARD_CAP`]; [`MetaError::Contended`] when the
    /// document landed and the root could not be advanced (the outcome is
    /// uncertain: retry).
    pub fn put(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        marker_buf: &mut [u8],
        body_buf: &mut [u8],
    ) -> Result<Put, MetaError> {
        let outcome = self.put_inner(name, source, require_absent, marker_buf, body_buf);
        self.invalidate();
        outcome
    }

    /// Removes `name`; whether there was one.
    ///
    /// # Errors
    ///
    /// As [`DocSet::delete`], and [`MetaError::Contended`] as [`Directory::put`].
    pub fn delete(&self, name: &str, marker_buf: &mut [u8]) -> Result<bool, MetaError> {
        let outcome = self.delete_inner(name, marker_buf);
        self.invalidate();
        outcome
    }
}
