//! The change counters beside a registry shard: `<namespace>/registry/<n>.rev`
//! holds one `<tenant> <rev>` line a tenant, in byte order, where `rev` counts
//! the changes made to the tenant's jobs. A scheduler that finds a shard's own
//! register moved reads this one and re-reads only the tenants whose counter
//! changed. The shard's bytes do not change, so a build that does not know
//! this register reads the shard as before.

use crate::error::{FormatError, corrupt};
use crate::schedule_registry::{
    MAX_REGISTRY_ENTRIES, MAX_TENANT_ID_BYTES, REGISTRY_SHARDS, check_base, check_namespace,
    check_tenant_id,
};

const WHAT: &str = "schedule registry revisions";

/// The most bytes of a `.rev` register: an entry is an id, a space, a counter
/// of at most ten digits and a newline.
pub const MAX_REV_BYTES: usize = MAX_REGISTRY_ENTRIES * (MAX_TENANT_ID_BYTES + 12);

/// The key of a shard's revision register.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in
/// `/`, a namespace that is not a plain path segment, or a shard past
/// [`REGISTRY_SHARDS`].
pub fn registry_rev_key_in(
    base: &str,
    namespace: &str,
    shard: usize,
) -> Result<String, FormatError> {
    check_base(base)?;
    check_namespace(namespace)?;
    if shard >= REGISTRY_SHARDS {
        return Err(corrupt(WHAT, "a shard is below the shard count"));
    }
    // ALLOC: one key, the length of its parts.
    Ok(format!("{base}{namespace}/registry/{shard:03}.rev"))
}

/// A shard's tenants and their change counters, in byte order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RegistryRevs {
    entries: Vec<(String, u32)>,
}

impl RegistryRevs {
    /// No tenant counted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads a register's value.
    ///
    /// # Errors
    ///
    /// [`FormatError::Corrupt`] for a line that is not `<id> <counter>`, ids
    /// out of order or repeated, or a counter that is not a plain decimal of
    /// at most ten digits; [`FormatError::TooLarge`] past the bounds.
    pub fn parse(bytes: &[u8]) -> Result<Self, FormatError> {
        if bytes.len() > MAX_REV_BYTES {
            return Err(FormatError::TooLarge {
                what: WHAT,
                limit: MAX_REV_BYTES as u64,
                actual: bytes.len() as u64,
            });
        }
        let text = std::str::from_utf8(bytes).map_err(|_| corrupt(WHAT, "text is UTF-8"))?;
        // ALLOC: entries, at most MAX_REGISTRY_ENTRIES.
        let mut entries: Vec<(String, u32)> = Vec::new();
        if text.is_empty() {
            return Ok(Self { entries });
        }
        let body = text
            .strip_suffix('\n')
            .ok_or_else(|| corrupt(WHAT, "every line ends in a newline"))?;
        for line in body.split('\n') {
            // The counter is digits only, so the last space ends the id even
            // when the id holds spaces.
            let (id, count) = line
                .rsplit_once(' ')
                .ok_or_else(|| corrupt(WHAT, "a line is an id, a space and a counter"))?;
            check_tenant_id(id)?;
            if count.is_empty()
                || count.len() > 10
                || !count.bytes().all(|b| b.is_ascii_digit())
                || (count.len() > 1 && count.starts_with('0'))
            {
                return Err(corrupt(WHAT, "a counter is a plain decimal of ten digits"));
            }
            let rev: u32 = count
                .parse()
                .map_err(|_| corrupt(WHAT, "a counter fits 32 bits"))?;
            if entries.last().is_some_and(|(last, _)| last.as_str() >= id) {
                return Err(corrupt(WHAT, "ids are in byte order, each once"));
            }
            if entries.len() >= MAX_REGISTRY_ENTRIES {
                return Err(FormatError::TooLarge {
                    what: WHAT,
                    limit: MAX_REGISTRY_ENTRIES as u64,
                    actual: (entries.len() as u64).saturating_add(1),
                });
            }
            // ALLOC: one id each, at most MAX_REGISTRY_ENTRIES.
            entries.push((id.to_owned(), rev));
        }
        Ok(Self { entries })
    }

    /// The value, as the bytes of a register.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        use std::fmt::Write as _;
        // ALLOC: one value, at most MAX_REV_BYTES.
        let mut out = String::with_capacity(self.entries.len().saturating_mul(24));
        for (id, rev) in &self.entries {
            let _ = writeln!(out, "{id} {rev}");
        }
        out.into_bytes()
    }

    /// The tenant's counter; none when it was never changed.
    #[must_use]
    pub fn rev(&self, tenant: &str) -> Option<u32> {
        self.entries
            .binary_search_by(|(id, _)| id.as_str().cmp(tenant))
            .ok()
            .and_then(|at| self.entries.get(at))
            .map(|(_, rev)| *rev)
    }

    /// Adds one to the tenant's counter (wrapping), naming the tenant when it
    /// was not; the new counter.
    ///
    /// # Errors
    ///
    /// [`FormatError::TooLarge`] when a new tenant would pass
    /// [`MAX_REGISTRY_ENTRIES`]; [`FormatError::Corrupt`] for an invalid id.
    pub fn bump(&mut self, tenant: &str) -> Result<u32, FormatError> {
        self.bump_from(tenant, 1)
    }

    /// As [`Self::bump`], where a tenant not yet counted starts at `start`: a
    /// tenant whose entry was pruned and comes back must not repeat a counter
    /// a reader may have kept, so the caller passes a value it cannot have
    /// seen.
    ///
    /// # Errors
    ///
    /// As [`Self::bump`].
    pub fn bump_from(&mut self, tenant: &str, start: u32) -> Result<u32, FormatError> {
        check_tenant_id(tenant)?;
        match self
            .entries
            .binary_search_by(|(id, _)| id.as_str().cmp(tenant))
        {
            Ok(at) => {
                let Some(entry) = self.entries.get_mut(at) else {
                    return Err(corrupt(WHAT, "an entry"));
                };
                entry.1 = entry.1.wrapping_add(1);
                Ok(entry.1)
            }
            Err(at) => {
                if self.entries.len() >= MAX_REGISTRY_ENTRIES {
                    return Err(FormatError::TooLarge {
                        what: WHAT,
                        limit: MAX_REGISTRY_ENTRIES as u64,
                        actual: (self.entries.len() as u64).saturating_add(1),
                    });
                }
                // ALLOC: one id, at most MAX_REGISTRY_ENTRIES kept.
                self.entries.insert(at, (tenant.to_owned(), start));
                Ok(start)
            }
        }
    }

    /// Drops the tenant's counter: whether it was there.
    pub fn remove(&mut self, tenant: &str) -> bool {
        match self
            .entries
            .binary_search_by(|(id, _)| id.as_str().cmp(tenant))
        {
            Ok(at) => {
                self.entries.remove(at);
                true
            }
            Err(_) => false,
        }
    }

    /// Keeps the counters of the tenants `keep` says are named; how many it
    /// dropped.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) -> usize {
        let before = self.entries.len();
        self.entries.retain(|(id, _)| keep(id));
        before.saturating_sub(self.entries.len())
    }

    /// How many tenants are counted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no tenant is counted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
