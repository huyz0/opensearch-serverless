//! Listing a departed node's packs once.
//!
//! A Java node that left is in no ledger the collector can trust: a run of
//! spent ordinals hides the packs behind it from the version-1 ledger. The
//! first collector to see it gone lists `packs/<node>/` and records what it
//! found in `packs/index/retired/<node>` (see [`oss_format::PackRetired`]),
//! so the node is listed once, whoever asks next. A node holding more than
//! [`MAX_RETIRED_KEYS`] packs records only that, and is never listed again.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::{MAX_SIDECAR_EPOCHS, PackRetired, node_pack_key, pack_retired_key};

use super::PackError;

/// The most pack keys a retirement lists before it gives up on the node.
pub const MAX_RETIRED_KEYS: usize = 10_000;

/// The most a record read keeps: the sidecar cap and two bytes.
const READ_BYTES: usize = 260 << 10;

/// Keys a LIST page asks for.
const PAGE: usize = 1000;

/// Reads and writes the retirement records of one deployment.
pub struct PackRetirer {
    store: Arc<dyn BlobStore>,
    base: String,
}

impl std::fmt::Debug for PackRetirer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackRetirer")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl PackRetirer {
    /// Retirement under `base` (empty, or ending in `/`).
    pub fn new(store: Arc<dyn BlobStore>, base: &str) -> Self {
        Self {
            store,
            // ALLOC: the base, once a retirer.
            base: base.to_owned(),
        }
    }

    /// The record of `node`, if one was made.
    ///
    /// # Errors
    ///
    /// The store's failures; a register that is not a record.
    pub fn read(&self, node: &str) -> Result<Option<PackRetired>, PackError> {
        let key = pack_retired_key(&self.base, node)?;
        // ALLOC: one buffer a record read, at most READ_BYTES.
        let mut buf = vec![0u8; READ_BYTES];
        match self.store.read_register(&key, &mut buf)? {
            Some(read) => Ok(Some(PackRetired::parse(
                buf.get(..read.len).unwrap_or_default(),
            )?)),
            None => Ok(None),
        }
    }

    /// The record of `node`: the one already made, else the one this call
    /// makes by listing `packs/<node>/`. Two callers racing record one
    /// listing and both return it.
    ///
    /// # Errors
    ///
    /// The store's failures.
    pub fn retire(&self, node: &str) -> Result<PackRetired, PackError> {
        if let Some(done) = self.read(node)? {
            return Ok(done);
        }
        let made = self.scan(node)?;
        let key = pack_retired_key(&self.base, node)?;
        match self.store.create_register(&key, &made.encode()?)? {
            oss_blob::SwapOutcome::Applied(_) => Ok(made),
            _ => self.read(node)?.ok_or(PackError::LedgerBusy),
        }
    }

    /// Lists the node's epochs and their packs, or notes that there are too
    /// many.
    fn scan(&self, node: &str) -> Result<PackRetired, PackError> {
        let first = node_pack_key(&self.base, node, 0, 0)?;
        let dir = first
            .rsplit_once("e=")
            .map_or(first.as_str(), |(dir, _)| dir);
        // ALLOC: the epoch directories, at most MAX_SIDECAR_EPOCHS plus one.
        let mut epochs: Vec<String> = Vec::new();
        // A page that stopped at its bound holds one more than the cap, so the
        // length alone says there are too many.
        // LIST: once a departed node, from the collector's pass only; recorded.
        self.store.list_children(
            dir,
            None,
            MAX_SIDECAR_EPOCHS.saturating_add(1),
            &mut |child| {
                if child
                    .rsplit('/')
                    .nth(1)
                    .is_some_and(|c| c.starts_with("e="))
                {
                    // ALLOC: one child key, bounded by the page above.
                    epochs.push(child.to_owned());
                }
            },
        )?;
        if epochs.len() > MAX_SIDECAR_EPOCHS {
            return Ok(PackRetired::over_cap());
        }
        // ALLOC: one pair a pack, at most MAX_RETIRED_KEYS.
        let mut packs: Vec<(u64, u64)> = Vec::new();
        for epoch_dir in &epochs {
            let Some(epoch) = epoch_dir
                .rsplit('/')
                .nth(1)
                .and_then(|c| c.strip_prefix("e="))
                .and_then(|n| n.parse::<u64>().ok())
            else {
                continue;
            };
            let mut after: Option<String> = None;
            loop {
                // ALLOC: one page of keys, at most PAGE.
                let mut page: Vec<String> = Vec::new();
                // LIST: one epoch directory of a departed node, by page, capped.
                let more =
                    self.store
                        .list_prefix(epoch_dir, after.as_deref(), PAGE, &mut |key, _| {
                            // ALLOC: one key, at most PAGE a page.
                            page.push(key.to_owned());
                        })?;
                for key in &page {
                    if let Some(ordinal) =
                        key.rsplit('/').next().and_then(|n| n.parse::<u64>().ok())
                    {
                        packs.push((epoch, ordinal));
                    }
                }
                if packs.len() > MAX_RETIRED_KEYS {
                    return Ok(PackRetired::over_cap());
                }
                if !more.truncated {
                    break;
                }
                after = page.last().cloned();
            }
        }
        Ok(PackRetired::listed(&packs).unwrap_or_else(|_| PackRetired::over_cap()))
    }
}
