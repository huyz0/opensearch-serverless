//! One disposable manifest per standalone shard. Reserve before reading the
//! live register. A collector that misses the reservation has already read
//! an equal or older commit. A collector that sees it can fence its producer.

use std::collections::HashSet;

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{CommitManifest, FileLocation, ShardRef};

use crate::JanitorError;

// The caller persists a unique operation ID before each capture or acquisition.
// A retry recognizes its own successful CAS even after a lost response.
const BUILDING: u8 = 1;
const READY: u8 = 2;
const HELD: u8 = 3;
const HEADER: usize = 17;

/// One standalone shard's checkpoint. Use [super::Collector::with_checkpoints]
/// for every sweep. The caller must separately exclude index removal and
/// orphan purge. Protection covers term sweeps only.
pub struct Checkpoint<'a> {
    store: &'a dyn BlobStore,
    /// Where the shard's commit register is read, when not the object
    /// store's own. The slot itself stays in the object store.
    registers: Option<&'a dyn StateStore>,
    base: &'a str,
    shard: ShardRef<'a>,
    key: String,
}

impl<'a> Checkpoint<'a> {
    /// Address the slot outside the shard's listing.
    ///
    /// # Errors
    /// Refuses invalid paths.
    pub fn new(
        store: &'a dyn BlobStore,
        base: &'a str,
        shard: ShardRef<'a>,
    ) -> Result<Self, JanitorError> {
        // ALLOC: one derived key, bounded by the shard path and constant prefix.
        let path = shard.base_path(base)?;
        let key = [base, "checkpoints-v1/", &path[base.len()..], "slot"].concat();
        Ok(Self {
            store,
            registers: None,
            base,
            shard,
            key,
        })
    }

    /// Reads the shard's commit register from `registers`, the
    /// deployment's register store, instead of the object store's own.
    #[must_use]
    pub fn with_registers(mut self, registers: &'a dyn StateStore) -> Self {
        self.registers = Some(registers);
        self
    }

    /// Reserve before reading the current commit. Supply a unique durable
    /// capture ID and scratch space for a 17-byte header and the manifest.
    /// A retry returns the same generation while that capture remains ready.
    ///
    /// # Errors
    /// An occupied slot, lost race, unsupported commit, small buffer or I/O error.
    pub fn capture(&self, id: u128, buf: &mut [u8]) -> Result<u64, JanitorError> {
        let Some(header) = buf.get_mut(..HEADER) else {
            return Err(JanitorError::Refused("checkpoint buffer too small"));
        };
        header[0] = BUILDING;
        header[1..].copy_from_slice(&id.to_be_bytes());
        let generation = match self.store.create_register(&self.key, header)? {
            SwapOutcome::Applied(generation) => generation,
            SwapOutcome::Conflict(_) => {
                let read = self
                    .store
                    .read_register(&self.key, buf)?
                    .filter(|r| r.len >= HEADER)
                    .ok_or(JanitorError::Refused("checkpoint occupied or retired"))?;
                match buf[0] {
                    BUILDING if read.len == HEADER => {
                        // The generation swap fences any slower capturer.
                        buf[1..HEADER].copy_from_slice(&id.to_be_bytes());
                        read.generation
                    }
                    READY if buf[1..HEADER] == id.to_be_bytes() => {
                        self.visit(&buf[HEADER..read.len], |_| Ok(()))?;
                        return Ok(read.generation);
                    }
                    _ => return Err(JanitorError::Refused("checkpoint unavailable")),
                }
            }
        };
        let key = self.shard.manifest_key(self.base)?;
        let commit = &mut buf[HEADER..];
        let read = match self.registers {
            Some(registers) => registers.read(&key, commit)?,
            None => self.store.read_register(&key, commit)?,
        }
        .ok_or(JanitorError::Refused("no published commit"))?;
        let end = HEADER.saturating_add(read.len);
        self.visit(&buf[HEADER..end], |_| Ok(()))?;
        buf[0] = READY;
        self.swap(generation, &buf[..end])
    }

    /// Acquire the exact generation with a unique durable acquisition ID.
    /// Retry with that ID after an ambiguous response. Returns the release
    /// token and the captured commit in the caller's buffer.
    ///
    /// # Errors
    /// Missing, changed or malformed checkpoint, or a storage error.
    pub fn acquire<'b>(
        &self,
        generation: u64,
        id: u128,
        buf: &'b mut [u8],
    ) -> Result<(u64, &'b [u8]), JanitorError> {
        let read = self
            .store
            .read_register(&self.key, buf)?
            .filter(|r| r.len > HEADER)
            .ok_or(JanitorError::Refused("checkpoint missing"))?;
        let record = &mut buf[..read.len];
        self.visit(&record[HEADER..], |_| Ok(()))?;
        let token = match record[0] {
            HELD if generation.checked_add(1) == Some(read.generation)
                && record[1..HEADER] == id.to_be_bytes() =>
            {
                read.generation
            }
            READY if generation == read.generation => {
                record[0] = HELD;
                record[1..HEADER].copy_from_slice(&id.to_be_bytes());
                self.swap(generation, record)?
            }
            _ => return Err(JanitorError::Refused("checkpoint unavailable")),
        };
        Ok((token, &record[HEADER..]))
    }

    /// Release after all consumers finish. A stale generation cannot remove
    /// a successor. Also accepts a capture generation to discard an unused slot.
    ///
    /// # Errors
    /// A conditional delete failed.
    pub fn release(&self, token: u64) -> Result<bool, JanitorError> {
        Ok(self.store.delete_register(&self.key, token)?)
    }

    /// Take held keys out of watch admission. For disposable records remember
    /// only names already watched, the sole possible deletion candidates.
    pub(super) fn inspect(
        &self,
        buf: &mut [u8],
        pins: &mut HashSet<String>,
        cap: usize,
        watched: impl Fn(&str) -> bool,
    ) -> Result<Option<Retirement>, JanitorError> {
        let Some(read) = self.store.read_register(&self.key, buf)? else {
            return Ok(None);
        };
        if read.len < HEADER {
            return Err(JanitorError::Pins("truncated checkpoint"));
        }
        let bytes = &buf[HEADER..read.len];
        let mut retirement = Retirement {
            generation: read.generation,
            names: HashSet::new(),
        };
        match buf[0] {
            BUILDING if bytes.is_empty() => {}
            READY => {
                self.visit(bytes, |key| {
                    if watched(&key) {
                        // ALLOC: bounded by the watched candidates.
                        retirement.names.insert(key);
                    }
                    Ok(())
                })?;
                if retirement.names.is_empty() {
                    return Ok(None);
                }
            }
            HELD => {
                self.visit(bytes, |key| {
                    if pins.len() >= cap && !pins.contains(&key) {
                        return Err(JanitorError::Pins("checkpoint pin limit exceeded"));
                    }
                    pins.insert(key);
                    Ok(())
                })?;
                return Ok(None);
            }
            _ => return Err(JanitorError::Pins("invalid checkpoint record")),
        }
        Ok(Some(retirement))
    }

    pub(super) fn retire(&self, pending: Retirement, due: &[String]) -> Result<(), JanitorError> {
        if !pending.names.is_empty() && !due.iter().any(|key| pending.names.contains(key)) {
            return Ok(());
        }
        if !self.release(pending.generation)? {
            return Err(JanitorError::Pins("checkpoint changed during retirement"));
        }
        Ok(())
    }

    fn swap(&self, generation: u64, value: &[u8]) -> Result<u64, JanitorError> {
        match self.store.swap_register(&self.key, generation, value)? {
            SwapOutcome::Applied(next) => Ok(next),
            SwapOutcome::Conflict(_) => Err(JanitorError::Refused("checkpoint changed")),
        }
    }

    fn visit(
        &self,
        bytes: &[u8],
        mut visit: impl FnMut(String) -> Result<(), JanitorError>,
    ) -> Result<(), JanitorError> {
        let manifest = CommitManifest::parse(bytes)?;
        for file in manifest.files() {
            if matches!(file.location, FileLocation::NodePacked { .. }) {
                return Err(JanitorError::Refused(
                    "node packs have independent reclamation",
                ));
            }
            let (key, _) = self.shard.blob_key(self.base, &file.name, &file.location)?;
            visit(key)?;
        }
        Ok(())
    }
}

pub(super) struct Retirement {
    generation: u64,
    names: HashSet<String>,
}
