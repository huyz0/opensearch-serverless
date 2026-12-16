//! Writable, isolated deployments over sealed immutable object prefixes.
//! Only published data is inherited. Node logs, leases, secrets, mutable
//! cluster services and GC inventories always belong to the child.

mod listing;
pub mod live;
mod registers;
mod session;

use std::sync::Arc;

use crate::register::known::KnownVersions;
use crate::store::{
    BlobStore, ByteRange, CreateOutcome, GetOutcome, ListPage, ObjectMeta, check_key,
};
use crate::{BlobError, BlobResult, ChunkSink, ChunkSource, Meter, RegisterRead, SwapOutcome};

const INVALID: BlobError = BlobError::InvalidArgument("invalid branch name or base");
const ROOT: &str = "branch-store-v1/";
const MAX_NAME: usize = 255;

/// A deployment rooted at a sealed prefix, optionally restricted to one index.
/// All access goes through logical keys with an empty deployment base.
/// The backing bucket's branch-store-v1 directory must be reserved for this store.
pub struct BranchStore {
    session: Option<std::sync::Mutex<Option<Arc<live::Session>>>>,
    inner: Arc<dyn BlobStore>,
    local: String,
    source: String,
    index: Option<String>,
    inherited: KnownVersions,
    adapt: fn(&Self, &str, &mut [u8], usize) -> BlobResult<usize>,
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '#', ':', '\0', '\n', '\r'])
}

fn root(name: &str) -> BlobResult<String> {
    if !valid(name)
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
    {
        return Err(INVALID);
    }
    // ALLOC: one bounded branch prefix.
    Ok([ROOT, name, "/"].concat())
}

fn reserved(base: &str) -> bool {
    base.split(['/', '\\'])
        .find(|part| !part.trim_end_matches(['.', ' ']).is_empty())
        .is_some_and(|first| {
            first
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(ROOT.trim_end_matches('/'))
                || first
                    .trim_end_matches(['.', ' '])
                    .eq_ignore_ascii_case("live-child-v1")
        })
}

fn validate(source: &str, index: Option<&str>) -> BlobResult<()> {
    if source.len() > MAX_NAME
        || !source
            .strip_suffix('/')
            .is_some_and(|s| s.split('/').all(valid))
        || reserved(source)
        || index.is_some_and(|i| !valid(i))
    {
        return Err(INVALID);
    }
    Ok(())
}

impl BranchStore {
    /// Mark a drained deployment as sealed. All writers must already have
    /// stopped. The marker prevents accidental restarts by aware nodes.
    ///
    /// # Errors
    /// Invalid prefix or a storage error.
    pub fn seal(store: &dyn BlobStore, source: &str) -> BlobResult<()> {
        validate(source, None)?;
        Self::reject_live(store, source)?;
        store.create_register(&[source, "branch-sealed-v1"].concat(), b"sealed")?;
        Ok(())
    }

    /// Check a direct deployment at bootstrap. A branch's reserved
    /// namespace can never be used as a direct deployment.
    ///
    /// # Errors
    /// A storage error or reserved prefix.
    pub fn sealed(store: &dyn BlobStore, base: &str) -> BlobResult<bool> {
        if reserved(base) {
            return Err(INVALID);
        }
        Self::reject_live(store, base)?;
        Ok(store.head(&[base, "branch-sealed-v1"].concat())?.is_some())
    }

    fn reject_live(store: &dyn BlobStore, base: &str) -> BlobResult<()> {
        // ALLOC: one deployment marker during bootstrap.
        if store.head(&[base, "branch-live-v1"].concat())?.is_some() {
            return Err(BlobError::InvalidArgument(
                "live deployment requires OSS_BRANCH_CATALOG",
            ));
        }
        Ok(())
    }

    /// Retire a drained deployment. Keep the name reserved against accidental
    /// reuse of its objects. Existing mounts must stop before retirement.
    ///
    /// # Errors
    /// Missing branch, concurrent retirement or unavailable storage.
    pub fn retire(store: &dyn BlobStore, name: &str) -> BlobResult<()> {
        let key = root(name)? + "root";
        let mut buf = [0; 2 * MAX_NAME + 1];
        let read = store
            .read_register(&key, &mut buf)?
            .ok_or(BlobError::NotFound)?;
        if read.len == 0 {
            return Ok(());
        }
        match store.swap_register(&key, read.generation, &[])? {
            SwapOutcome::Applied(_) => Ok(()),
            SwapOutcome::Conflict(_) => Err(BlobError::Conflict),
        }
    }

    /// Purge the local objects of a retired, drained branch. Repeat after
    /// interruption. The root stays retired and the base remains untouched.
    ///
    /// # Errors
    /// Unknown or active branch, or a storage failure.
    pub fn purge(store: &dyn BlobStore, name: &str) -> BlobResult<()> {
        let prefix = root(name)?;
        let mut buf = [0; 2 * MAX_NAME + 1];
        let read = store
            .read_register(&[&prefix, "root"].concat(), &mut buf)?
            .ok_or(BlobError::NotFound)?;
        if read.len != 0 {
            return Err(BlobError::Conflict);
        }
        let objects = prefix + "objects/";
        loop {
            // ALLOC: one batch with at most 64 physical keys.
            let mut keys = Vec::with_capacity(64);
            // LIST: explicit cleanup after retirement, never traverse the sealed source.
            let page = store.list_prefix(&objects, None, 64, &mut |k, _| {
                // ALLOC: one bounded key per page entry.
                keys.push(k.to_owned());
            })?;
            if keys.iter().any(|k| !k.starts_with(&objects)) || (keys.is_empty() && page.truncated)
            {
                return Err(BlobError::Protocol("invalid branch cleanup page"));
            }
            if !keys.is_empty() {
                // ALLOC: at most 64 borrowed names.
                let batch: Vec<_> = keys.iter().map(String::as_str).collect();
                store.delete_many(&batch)?;
            }
            if !page.truncated {
                return Ok(());
            }
        }
    }

    /// Fork a permanently sealed deployment into a fresh named child.
    /// The caller must have drained writers, collectors and pending publications
    /// and made the source read-only. No descriptor enumeration occurs.
    ///
    /// # Errors
    /// Invalid names, an existing branch or a failed conditional create.
    pub fn fork(
        store: &dyn BlobStore,
        name: &str,
        source: &str,
        index: Option<&str>,
    ) -> BlobResult<()> {
        validate(source, index)?;
        // ALLOC: two bounded names and the key of one control record.
        let key = root(name)? + "root";
        let record = [source, "\n", index.unwrap_or("")].concat();
        if store
            .head(&[source, "branch-sealed-v1"].concat())?
            .is_none()
        {
            return Err(BlobError::InvalidArgument(
                "drain and seal the source before forking",
            ));
        }
        match store.create_register(&key, record.as_bytes())? {
            SwapOutcome::Applied(_) => Ok(()),
            SwapOutcome::Conflict(_) => Err(BlobError::Conflict),
        }
    }

    /// Reopen a branch from its single immutable control record.
    ///
    /// # Errors
    /// Missing or malformed branch, or a store failure.
    pub fn open(inner: Arc<dyn BlobStore>, name: &str) -> BlobResult<Self> {
        let prefix = root(name)?;
        let mut buf = [0; 2 * MAX_NAME + 1];
        let read = inner
            .read_register(&[&prefix, "root"].concat(), &mut buf)?
            .filter(|r| r.len > 0)
            .ok_or(BlobError::NotFound)?;
        let (source, index) = std::str::from_utf8(&buf[..read.len])
            .map_err(|_| INVALID)?
            .split_once('\n')
            .ok_or(INVALID)?;
        let index = (!index.is_empty()).then_some(index);
        validate(source, index)?;
        // ALLOC: one control record per mount, each field at most MAX_NAME.
        Ok(Self {
            session: None,
            inner,
            local: prefix + "objects/",
            // ALLOC: one source prefix per mount, at most MAX_NAME.
            source: source.to_owned(),
            index: index.map(str::to_owned),
            inherited: KnownVersions::default(),
            adapt: |_, _, _, len| Ok(len),
        })
    }

    /// Reject a writer identity with existing source packs, including a
    /// retired writer whose ledger has already been collected.
    ///
    /// # Errors
    /// Invalid identity, occupied pack namespace or listing failure.
    pub fn check_pack_writer(&self, node: &str) -> BlobResult<()> {
        let _held = self.admit()?;
        if !valid(node) {
            return Err(INVALID);
        }
        // ALLOC: one bounded node prefix at startup.
        let prefix = [self.source.as_str(), "packs/", node, "/"].concat();
        // LIST: a retired writer may have packs without a ledger. Probe one key once at mount.
        let page = self.inner.list_prefix(&prefix, None, 1, &mut |_, _| {})?;
        if page.keys != 0 {
            return Err(BlobError::InvalidArgument("choose a fresh branch node id"));
        }
        Ok(())
    }

    /// Transform inherited register values before the node sees them.
    /// This is never applied to values published by this branch.
    #[must_use]
    pub fn with_adapter(
        mut self,
        adapt: fn(&Self, &str, &mut [u8], usize) -> BlobResult<usize>,
    ) -> Self {
        self.adapt = adapt;
        self
    }

    /// Whether an inherited head predates first publication at a live cut.
    /// This checks catalog metadata only. Offline cuts require a complete drain.
    ///
    /// # Errors
    /// An invalid manifest key or unreadable catalog.
    pub fn unpublished(&self, manifest: &str) -> BlobResult<bool> {
        let _held = self.admit()?;
        Ok(self.local.starts_with("live-child-v1/")
            && self.inner.head(&self.parent(manifest)?)?.is_none())
    }

    fn local_key(&self, key: &str) -> BlobResult<String> {
        check_key(key)?;
        if key.contains(['\\', ':', '\0']) || key.split('/').any(|s| matches!(s, "." | ".." | "")) {
            return Err(BlobError::InvalidArgument("invalid branch object key"));
        }
        // ALLOC: one bounded physical key.
        let physical = [&self.local, key].concat();
        self.inner.validate_key(&physical)?;
        Ok(physical)
    }

    fn inherits(&self, key: &str) -> bool {
        Self::in_scope(self.index.as_deref(), key)
    }

    fn in_scope(index: Option<&str>, key: &str) -> bool {
        if let Some(name) = key.strip_prefix("indices/") {
            return index.is_none_or(|i| i == name);
        }
        if let Some(rest) = key.strip_prefix("segments/") {
            return index.is_none_or(|i| rest.split_once('#').is_some_and(|(name, _)| name == i));
        }
        if let Some(head) = key.strip_prefix("shards/")
            && !head.contains('/')
        {
            return head.split_once('-').is_some_and(|(stripe, suffix)| {
                stripe.len() == 2
                    && stripe.bytes().all(|b| b.is_ascii_hexdigit())
                    && suffix.rsplit_once('#').is_some_and(|(name, number)| {
                        number.parse::<u32>().is_ok() && index.is_none_or(|i| i == name)
                    })
            });
        }
        // A fork carries the source's security as of its cut, whatever its
        // scope (ADR 0216); the child's changes stay in its own prefix.
        pack_data(key)
            || key.starts_with("security/")
            || key.starts_with("shards/security/")
            || (index.is_none()
                && (key.starts_with("buckets/")
                    || key.starts_with("bucket-open/")
                    || key.starts_with("templates/")
                    || key.starts_with("shards/templates/")
                    || key == "cluster/config/settings"))
    }

    fn parent(&self, key: &str) -> BlobResult<String> {
        // ALLOC: bounded source prefix and logical key.
        let object = [&self.source, key].concat();
        self.inner.validate_key(&object)?;
        Ok(object)
    }
}

fn pack_data(key: &str) -> bool {
    let mut parts = key.split('/');
    let number = |s: &str| s.len() == 20 && s.parse::<u64>().is_ok();
    parts.next() == Some("packs")
        && parts.next().is_some_and(|s| !s.is_empty())
        && parts
            .next()
            .and_then(|s| s.strip_prefix("e="))
            .is_some_and(number)
        && parts.next().is_some_and(number)
        && parts.next().is_none()
}

impl BlobStore for BranchStore {
    fn meter(&self) -> &Meter {
        self.inner.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let _held = self.admit()?;
        let local = self.local_key(key)?;
        if self.register(key) {
            return self.get_register(key, &local, range, buf, sink);
        }
        match self.inner.get(&local, range, buf, sink) {
            Err(BlobError::NotFound) if self.inherits(key) => {
                self.inner.get(&self.parent(key)?, range, buf, sink)
            }
            result => result,
        }
    }

    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        let _held = self.admit()?;
        self.inner.put(&self.local_key(key)?, body, buf)
    }

    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        let _held = self.admit()?;
        let local = self.local_key(key)?;
        // Writes enter the child's own term or node epoch. Immutable files
        // are fenced by conditional create in that namespace.
        if self.register(key) {
            return Err(BlobError::InvalidArgument("use register CAS"));
        }
        self.inner.create_if_absent(&local, body, buf)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        let _held = self.admit()?;
        match self.inner.head(&self.local_key(key)?)? {
            None if self.inherits(key) => self.inner.head(&self.parent(key)?),
            Some(meta) if self.register(key) && meta.len == 8 => Ok(None),
            result => Ok(result),
        }
    }

    fn age_millis(&self, key: &str) -> BlobResult<Option<u64>> {
        let _held = self.admit()?;
        self.inner.age_millis(&self.local_key(key)?)
    }

    fn delete(&self, key: &str) -> BlobResult<()> {
        let _held = self.admit()?;
        let local = self.local_key(key)?;
        if self.register(key) {
            return self.mask(&local);
        }
        self.inner.delete(&local)
    }

    fn delete_many(&self, keys: &[&str]) -> BlobResult<()> {
        let _held = self.admit()?;
        for key in keys {
            self.local_key(key)?;
        }
        for page in keys.chunks(crate::MAX_DELETE_KEYS) {
            // ALLOC: one physical delete page of at most MAX_DELETE_KEYS.
            let mut batch = Vec::with_capacity(page.len());
            for key in page {
                if self.register(key) {
                    self.delete(key)?;
                } else {
                    batch.push(self.local_key(key)?);
                }
            }
            // ALLOC: at most MAX_DELETE_KEYS borrowed names.
            let names: Vec<_> = batch.iter().map(String::as_str).collect();
            if !names.is_empty() {
                self.inner.delete_many(&names)?;
            }
        }
        Ok(())
    }

    // LIST: callers explicitly request enumeration of a logical prefix.
    fn list_prefix(
        &self,
        prefix: &str,
        after: Option<&str>,
        max: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        let _held = self.admit()?;
        // LIST: merge explicit descriptor pages. Maintenance lists only child objects.
        self.list(prefix, after, max, visit)
    }

    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let _held = self.admit()?;
        self.read(key, buf)
    }
    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let _held = self.admit()?;
        self.replace(key, expected, value)
    }
    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        let _held = self.admit()?;
        self.replace(key, 0, value)
    }
    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        let _held = self.admit()?;
        if !self.register(key) {
            return self.inner.delete_register(&self.local_key(key)?, expected);
        }
        if expected == 0 {
            return Ok(false);
        }
        Ok(matches!(
            self.cas(key, expected, &[])?,
            SwapOutcome::Applied(_)
        ))
    }
    fn validate_key(&self, key: &str) -> BlobResult<()> {
        let _held = self.admit()?;
        self.local_key(key)?;
        if self.inherits(key) {
            self.parent(key)?;
        }
        Ok(())
    }
}
