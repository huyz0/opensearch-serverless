//! Holdings records (docs/specs/ebs-holdings): which shards a node holds a
//! copy of, so a lost node's shards are repaired by reading its record
//! alone, at O(its holdings), with nothing scanning every shard.
//!
//! A node's record is `HOLDINGS_CHUNKS` registers of a [`StateStore`],
//! keyed by its node id, so it is found again after any restart; the keys
//! and bytes are `oss_format::holdings`'. One process at a time owns a
//! record: [`Holdings::claim`] swaps the owner register to its ephemeral
//! id, and every chunk names the process that last wrote it. A process
//! that finds a chunk written by another rewrites it under its own name
//! only while the owner register still names it, so an older process of
//! the same node is fenced by compare-and-swap, never by a lock. Writes
//! come at placement rate, and only when a chunk's set changes.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobError, StateStore, SwapOutcome};
use oss_format::{
    FormatError, HOLDINGS_CHUNKS, check_ephemeral, check_holding_line, decode_holdings_chunk,
    decode_holdings_owner, encode_holdings_chunk, holding_index, holding_key, holdings_chunk_key,
    holdings_owner_key,
};

use crate::placement::murmur3;

mod clear;
mod each;
pub mod pending;
mod prune;
mod reconcile;

pub use clear::Cleared;

pub use reconcile::Reconciled;

pub use oss_format::{HOLDINGS_CHUNKS as CHUNKS, MAX_HOLDING_NAME as MAX_NAME};

/// Writes of one register before a change gives up on conflicts and
/// ambiguous errors.
pub const ATTEMPTS: usize = 8;

/// The buffer a chunk is first read into; a larger chunk is read once
/// more into the store's `max_value`.
const FIRST_READ: usize = 64 << 10;

/// The buffer the owner register is read into: an ephemeral id.
const OWNER_READ: usize = 256;

/// Why a holdings call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldingsError {
    /// Another process of the node claimed the record: this one must write
    /// nothing more to it and confirm no copy on it.
    Fenced,
    /// A shard name, node id, ephemeral id or base the record cannot hold;
    /// nothing was sent.
    Refused(FormatError),
    /// A chunk would pass the store's `max_value`; it was not written.
    Full,
    /// A register held bytes that are not a holdings value.
    Corrupt(FormatError),
    /// The store failed: a definite error at once, or the last error after
    /// [`ATTEMPTS`] writes that did not apply ([`BlobError::Conflict`] for
    /// conflicts). After `add`, the shard may or may not be recorded.
    Store(BlobError),
}

impl fmt::Display for HoldingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fenced => f.write_str("another process owns the holdings record"),
            Self::Refused(e) => write!(f, "refused: {e}"),
            Self::Full => f.write_str("a holdings chunk would pass the store's value bound"),
            Self::Corrupt(e) => write!(f, "corrupt holdings register: {e}"),
            Self::Store(e) => write!(f, "state store: {e}"),
        }
    }
}

impl std::error::Error for HoldingsError {}

/// A holdings call's result.
pub type HoldingsResult<T> = Result<T, HoldingsError>;

/// The chunk a shard's name lives in, the same on every node: of a record
/// line, the chunk of its shard name.
#[must_use]
pub fn chunk_of(shard: &str) -> usize {
    let hash = usize::try_from(murmur3(&[holding_key(shard)]).unsigned_abs()).unwrap_or(0);
    hash.checked_rem(HOLDINGS_CHUNKS).unwrap_or(0)
}

/// One chunk as last read or written: its generation and exact bytes
/// (empty and [`ABSENT_GENERATION`] for none).
#[derive(Clone, Debug, Default)]
struct Chunk {
    generation: u64,
    value: Vec<u8>,
}

/// One process's hold on its node's record, with the chunks it has
/// touched kept in memory as their bytes, so a steady process reads
/// nothing. One `Holdings` a process: a second claim fences the first.
pub struct Holdings {
    state: Arc<dyn StateStore>,
    base: String,
    node: String,
    ephemeral: String,
    chunks: Mutex<HashMap<usize, Chunk>>,
}

impl Holdings {
    /// Claims `node`'s record under `base` for process `ephemeral`, which a
    /// process does once, while it holds its node's lease with that
    /// ephemeral id: swaps
    /// the owner register to it, one read and one swap (none when it
    /// already names `ephemeral`). Chunks are read when first changed.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a bad base or id, before any request;
    /// [`HoldingsError::Fenced`] when another process claimed the record
    /// after this call first read it; [`HoldingsError::Corrupt`] for an
    /// owner register that is not an id;
    /// [`HoldingsError::Store`] as for a change.
    pub fn claim(
        state: Arc<dyn StateStore>,
        base: &str,
        node: &str,
        ephemeral: &str,
    ) -> HoldingsResult<Self> {
        check_ephemeral(ephemeral).map_err(HoldingsError::Refused)?;
        let key = holdings_owner_key(base, node).map_err(HoldingsError::Refused)?;
        let mut last = BlobError::Conflict;
        let mut first: Option<Option<String>> = None;
        for _ in 0..ATTEMPTS {
            let (generation, owner) = read_owner(&*state, &key)?;
            if owner.as_deref() == Some(ephemeral) {
                return Ok(Self::new(state, base, node, ephemeral));
            }
            // An owner that appeared after the first read is a newer
            // process: this one stands down rather than take it back.
            match &first {
                None => first = Some(owner.clone()),
                Some(seen) if owner.is_some() && *seen != owner => {
                    return Err(HoldingsError::Fenced);
                }
                Some(_) => {}
            }
            match state.swap(&key, generation, ephemeral.as_bytes()) {
                Ok(SwapOutcome::Applied(_)) => return Ok(Self::new(state, base, node, ephemeral)),
                Ok(SwapOutcome::Conflict(_)) => last = BlobError::Conflict,
                Err(e) if definite(&e) => return Err(HoldingsError::Store(e)),
                Err(e) => last = e,
            }
        }
        Err(HoldingsError::Store(last))
    }

    fn new(state: Arc<dyn StateStore>, base: &str, node: &str, ephemeral: &str) -> Self {
        Self {
            state,
            // ALLOC: the record's base, once.
            base: base.to_owned(),
            // ALLOC: the node id, once.
            node: node.to_owned(),
            // ALLOC: the ephemeral id, once.
            ephemeral: ephemeral.to_owned(),
            // ALLOC: the chunks touched, at most the record's own bytes.
            chunks: Mutex::new(HashMap::new()),
        }
    }

    /// The ephemeral id of the process this record was claimed for.
    #[must_use]
    pub fn ephemeral(&self) -> &str {
        &self.ephemeral
    }

    /// Whether the owner register still names this process: one read. A
    /// caller confirms copies only while it does.
    ///
    /// # Errors
    ///
    /// The store's error, or a corrupt owner register.
    pub fn owned(&self) -> HoldingsResult<bool> {
        let key = holdings_owner_key(&self.base, &self.node).map_err(HoldingsError::Refused)?;
        Ok(read_owner(&*self.state, &key)?.1.as_deref() == Some(self.ephemeral.as_str()))
    }

    /// Records that this node holds a copy of `shard`, a record line: the
    /// shard's name, then its index's when known.
    ///
    /// # Errors
    ///
    /// As [`Holdings::apply`].
    pub fn add(&self, shard: &str) -> HoldingsResult<()> {
        self.apply(&[shard], &[])
    }

    /// Records that this node no longer holds `shard`.
    ///
    /// # Errors
    ///
    /// As [`Holdings::apply`].
    pub fn remove(&self, shard: &str) -> HoldingsResult<()> {
        self.apply(&[], &[shard])
    }

    /// Records `adds` (record lines) as held and `removes` (lines or shard
    /// names) as no longer held, matched by shard name, with one write a
    /// chunk whose set changes. A shard in both is added. A line naming no
    /// index keeps the index a recorded line names. A chunk that would
    /// pass the store's bound with the index names added is written with
    /// the added shards' names alone. Chunks are
    /// written in order; one that fails stops the call, the chunks before
    /// it stay written, and the whole batch may be applied again.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a bad shard name, before any request;
    /// [`HoldingsError::Fenced`] when another process claimed the record;
    /// [`HoldingsError::Full`]; [`HoldingsError::Corrupt`];
    /// [`HoldingsError::Store`].
    pub fn apply(&self, adds: &[&str], removes: &[&str]) -> HoldingsResult<()> {
        // ALLOC: one entry a name given, the caller's batch.
        let mut by_chunk: BTreeMap<usize, (Vec<&str>, Vec<&str>)> = BTreeMap::new();
        for &shard in adds {
            check_holding_line(shard).map_err(HoldingsError::Refused)?;
            by_chunk.entry(chunk_of(shard)).or_default().0.push(shard);
        }
        for &shard in removes {
            check_holding_line(shard).map_err(HoldingsError::Refused)?;
            by_chunk.entry(chunk_of(shard)).or_default().1.push(shard);
        }
        let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        for (chunk, (adds, removes)) in by_chunk {
            self.change(&mut chunks, chunk, (&adds, &removes), false, None)?;
        }
        Ok(())
    }

    /// Writes `chunk` with `adds` in and `removes` out, or, when `exact`,
    /// naming `adds` alone, rereading it on a conflict; whether it wrote.
    /// `before` sees each value the chunk holds before a write is sent,
    /// and answers false to leave the chunk as it is (`Ok(false)`).
    fn change(
        &self,
        chunks: &mut HashMap<usize, Chunk>,
        chunk: usize,
        (adds, removes): (&[&str], &[&str]),
        exact: bool,
        mut before: Option<&mut dyn FnMut(&Chunk) -> bool>,
    ) -> HoldingsResult<bool> {
        let key =
            holdings_chunk_key(&self.base, &self.node, chunk).map_err(HoldingsError::Refused)?;
        let mut last = BlobError::Conflict;
        for _ in 0..ATTEMPTS {
            let current = match chunks.remove(&chunk) {
                Some(current) => current,
                // ALLOC: one read buffer, at most the store's `max_value`.
                None => load(&*self.state, &key, &mut Vec::new())?,
            };
            let mut next = self.next_value(&current, adds, removes, exact, false)?;
            if next
                .as_ref()
                .is_some_and(|v| v.len() > self.state.max_value())
            {
                // Past the bound with the index names: every shard's name
                // alone, which every reader of the record still matches.
                next = self.next_value(&current, adds, removes, exact, true)?;
            }
            let Some(value) = next else {
                chunks.insert(chunk, current);
                return Ok(false);
            };
            if value.len() > self.state.max_value() {
                chunks.insert(chunk, current);
                return Err(HoldingsError::Full);
            }
            if before.as_mut().is_some_and(|before| !before(&current)) {
                chunks.insert(chunk, current);
                return Ok(false);
            }
            match self.state.swap(&key, current.generation, value.as_bytes()) {
                Ok(SwapOutcome::Applied(generation)) => {
                    chunks.insert(
                        chunk,
                        Chunk {
                            generation,
                            value: value.into_bytes(),
                        },
                    );
                    return Ok(true);
                }
                // Another writer, or an answer lost after the swap applied:
                // read the chunk again and decide on what it holds.
                Ok(SwapOutcome::Conflict(_)) => last = BlobError::Conflict,
                Err(e) if definite(&e) => return Err(HoldingsError::Store(e)),
                Err(e) => last = e,
            }
        }
        Err(HoldingsError::Store(last))
    }

    /// The chunk's next value after the change, or `None` when nothing is
    /// to be written: the set is unchanged and this process wrote it last.
    /// When `bare`, every line is written as its shard's name alone.
    fn next_value(
        &self,
        current: &Chunk,
        adds: &[&str],
        removes: &[&str],
        exact: bool,
        bare: bool,
    ) -> HoldingsResult<Option<String>> {
        let (owner, held) = decode(current)?;
        // By shard name, its line.
        let recorded: BTreeMap<&str, &str> =
            // ALLOC: one entry a line of one chunk, at most `max_value` bytes.
            held.iter().map(|line| (holding_key(line), *line)).collect();
        let mut shards = if exact {
            BTreeMap::new()
        } else {
            // ALLOC: one entry a line of one chunk, at most `max_value` bytes.
            recorded.clone()
        };
        for shard in removes {
            shards.remove(holding_key(shard));
        }
        for line in adds {
            let key = holding_key(line);
            // A line naming no index keeps the one given earlier in the
            // batch, else the one recorded.
            let line = match shards.get(key).or_else(|| recorded.get(key)) {
                Some(had) if holding_index(line).is_none() => *had,
                _ => *line,
            };
            shards.insert(key, line);
        }
        if bare {
            for (key, line) in &mut shards {
                *line = key;
            }
        }
        let ours = owner == Some(self.ephemeral.as_str());
        if (ours && shards.values().eq(held.iter())) || (owner.is_none() && shards.is_empty()) {
            return Ok(None);
        }
        // A chunk another process wrote is rewritten under this process's
        // name even when its set is unchanged, so an older process can no
        // longer write it; that, and creating a chunk, only while this
        // process owns the record, so a fenced or cleared process writes
        // nothing new.
        if !ours && !self.owned()? {
            return Err(HoldingsError::Fenced);
        }
        Ok(Some(encode_holdings_chunk(
            &self.ephemeral,
            shards.values().copied(),
        )))
    }

    /// Visits every shard `node`'s record names, by its name alone, for its
    /// repair: one read a chunk (two for a chunk past 64 KiB), no listing,
    /// several reads at once, a buffer each, in the order the reads end.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a bad base or node id; the store's
    /// error; a corrupt chunk.
    pub fn read(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        visit: &mut dyn FnMut(&str),
    ) -> HoldingsResult<()> {
        Self::read_lines(state, base, node, &mut |key, _| visit(key))
    }

    /// Visits every line `node`'s record holds, as [`Holdings::read`]: each
    /// shard's name, with its index's name when recorded.
    ///
    /// # Errors
    ///
    /// As [`Holdings::read`].
    pub fn read_lines(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        visit: &mut dyn FnMut(&str, Option<&str>),
    ) -> HoldingsResult<()> {
        Self::read_lines_of(state, base, node, 0..HOLDINGS_CHUNKS, visit)
    }

    /// [`Holdings::read_lines`] over `chunks` alone: one read a chunk,
    /// several at once, visited in the order the reads end.
    ///
    /// # Errors
    ///
    /// As [`Holdings::read`]; [`HoldingsError::Refused`] for a chunk past
    /// the record's.
    pub fn read_lines_of(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        chunks: impl IntoIterator<Item = usize>,
        visit: &mut dyn FnMut(&str, Option<&str>),
    ) -> HoldingsResult<()> {
        // ALLOC: one key a chunk, at most HOLDINGS_CHUNKS.
        let keys = chunks
            .into_iter()
            .map(|chunk| holdings_chunk_key(base, node, chunk).map_err(HoldingsError::Refused))
            .collect::<HoldingsResult<Vec<String>>>()?;
        each::read_each(state, &keys, &mut |_, current| {
            for line in decode(&current)?.1 {
                visit(holding_key(line), holding_index(line));
            }
            Ok(())
        })?;
        Ok(())
    }
}

/// A store error that retrying the same write cannot fix.
fn definite(e: &BlobError) -> bool {
    matches!(
        e,
        BlobError::CapacityExceeded
            | BlobError::InvalidArgument(_)
            | BlobError::Denied
            | BlobError::Unexpected(_)
    )
}

/// The owner register's generation and id ([`ABSENT_GENERATION`] and
/// `None` for none).
fn read_owner(state: &dyn StateStore, key: &str) -> HoldingsResult<(u64, Option<String>)> {
    let mut buf = [0u8; OWNER_READ];
    let read = state.read(key, &mut buf).map_err(|e| match e {
        BlobError::InvalidArgument(_) => {
            HoldingsError::Corrupt(oss_format::holdings_owner_too_long())
        }
        e => HoldingsError::Store(e),
    })?;
    match read {
        None => Ok((ABSENT_GENERATION, None)),
        Some(read) => {
            let bytes = buf.get(..read.len).unwrap_or(&[]);
            let id = decode_holdings_owner(bytes).map_err(HoldingsError::Corrupt)?;
            // ALLOC: one ephemeral id, at most 128 bytes.
            Ok((read.generation, Some(id.to_owned())))
        }
    }
}

/// A chunk's writer and names (`None` and none for an absent chunk).
fn decode(chunk: &Chunk) -> HoldingsResult<(Option<&str>, Vec<&str>)> {
    if chunk.generation == ABSENT_GENERATION {
        // ALLOC: none: an empty vector does not allocate.
        return Ok((None, Vec::new()));
    }
    let decoded = decode_holdings_chunk(&chunk.value).map_err(HoldingsError::Corrupt)?;
    Ok((Some(decoded.owner), decoded.shards))
}

/// Reads chunk register `key` through `buf`, keeping exactly its bytes; a
/// chunk past [`FIRST_READ`] is read once more at `max_value`.
fn load(state: &dyn StateStore, key: &str, buf: &mut Vec<u8>) -> HoldingsResult<Chunk> {
    let max = state.max_value();
    if buf.len() < FIRST_READ.min(max) {
        buf.resize(FIRST_READ.min(max), 0);
    }
    loop {
        match state.read(key, buf) {
            Ok(None) => return Ok(Chunk::default()),
            Ok(Some(read)) => {
                // ALLOC: one chunk's bytes, at most the store's `max_value`.
                let value = buf.get(..read.len).unwrap_or(&[]).to_vec();
                return Ok(Chunk {
                    generation: read.generation,
                    value,
                });
            }
            Err(BlobError::InvalidArgument(_)) if buf.len() < max => buf.resize(max, 0),
            Err(e) => return Err(HoldingsError::Store(e)),
        }
    }
}
