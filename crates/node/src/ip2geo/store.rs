//! A datasource's tables in the object store: records in 1 MiB objects, a

// ARITH: offsets are bounded by the index's record count (at most u32::MAX) and
// a chunk (at most 1 MiB), so no product or difference overflows u64 or usize;
// a difference is of two values of which the first is not smaller.
#![allow(clippy::arithmetic_side_effects)]
//! small index for each family, and one register naming the version in use.
//!
//! A version's objects are written first and the register is swapped last,
//! so a lookup sees the old version or the whole new one and never a table
//! half built. A lookup is the register, then the family's index, then one
//! ranged GET for each record chunk its span touches.

use std::cell::{Cell, RefCell};
use std::io::BufRead;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use oss_blob::state::StateStore;
use oss_blob::{BlobError, BlobStore, ByteRange, SliceSource, SwapOutcome};
use serde_json::{Value, json};

use super::index::INDEX_BYTES;
use super::{Family, Index, Layout, LoadError, Schema, Span, TableError, build, scan};

/// The longest register value of a datasource.
const MARKER_BYTES: usize = 32 * 1024;

/// What a datasource's store operation could not do.
#[derive(Debug)]
pub enum StoreError {
    /// A name or version that is not a plain lowercase segment.
    Name(String),
    /// The object store refused or failed.
    Blob(BlobError),
    /// The CSV did not load.
    Load(LoadError),
    /// A stored table or marker is damaged.
    Table(TableError),
    /// Another publish swapped the marker first.
    Conflict,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name(why) => f.write_str(why),
            Self::Blob(e) => write!(f, "object store: {e}"),
            Self::Load(e) => write!(f, "{e}"),
            Self::Table(e) => write!(f, "{e}"),
            Self::Conflict => f.write_str("the datasource changed while it was being published"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<BlobError> for StoreError {
    fn from(e: BlobError) -> Self {
        Self::Blob(e)
    }
}

impl From<TableError> for StoreError {
    fn from(e: TableError) -> Self {
        Self::Table(e)
    }
}

/// What the register of a datasource names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    /// The version whose objects are in use.
    pub version: String,
    /// The fields of its records.
    pub schema: Schema,
    /// IPv4 ranges in it.
    pub v4_ranges: u64,
    /// IPv6 ranges in it.
    pub v6_ranges: u64,
}

impl Marker {
    pub(super) fn encode(&self) -> Vec<u8> {
        json!({
            "version": self.version,
            "columns": self.schema.columns(),
            "widths": self.schema.widths(),
            "v4_ranges": self.v4_ranges,
            "v6_ranges": self.v6_ranges,
        })
        .to_string()
        .into_bytes()
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let bad = || {
            StoreError::Table(TableError::Corrupt(
                "the datasource marker is damaged".into(),
            ))
        };
        let v: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let list = |k: &str| v.get(k).and_then(Value::as_array);
        let columns: Option<Vec<String>> = list("columns")
            .map(|l| l.iter().map(|c| c.as_str().map(str::to_owned)).collect())
            .unwrap_or(None);
        let widths: Option<Vec<usize>> = list("widths")
            .map(|l| {
                l.iter()
                    .map(|w| w.as_u64().and_then(|w| usize::try_from(w).ok()))
                    .collect()
            })
            .unwrap_or(None);
        let count = |k: &str| v.get(k).and_then(Value::as_u64);
        let (Some(version), Some(columns), Some(widths), Some(v4_ranges), Some(v6_ranges)) = (
            text("version"),
            columns,
            widths,
            count("v4_ranges"),
            count("v6_ranges"),
        ) else {
            return Err(bad());
        };
        check_segment(&version, "version")?;
        Ok(Self {
            version,
            schema: Schema::from_parts(columns, widths)?,
            v4_ranges,
            v6_ranges,
        })
    }
}

pub(super) fn check_segment(text: &str, what: &str) -> Result<(), StoreError> {
    let ok = !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        // ALLOC: error path; one message.
        Err(StoreError::Name(format!(
            "a datasource {what} is 1 to 64 of a-z, 0-9, '-' and '_'"
        )))
    }
}

/// The ip2geo datasources of one deployment.
pub struct TableStore {
    pub(super) store: Arc<dyn BlobStore>,
    /// Where the marker and retired registers are: the node's plugin state store.
    pub(super) state: Arc<dyn StateStore>,
    pub(super) base: String,
}

impl TableStore {
    /// The datasources under `base`, which is empty or ends in `/`.
    ///
    /// # Errors
    ///
    /// A base that is not empty and does not end in `/`.
    pub fn new(store: &Arc<dyn BlobStore>, base: &str) -> Result<Self, StoreError> {
        if !(base.is_empty() || base.ends_with('/')) {
            return Err(StoreError::Name("a base is empty or ends in '/'".into()));
        }
        Ok(Self {
            store: Arc::clone(store),
            state: oss_meta::plugin_state(store),
            // ALLOC: one copy of the base, once.
            base: base.to_owned(),
        })
    }

    /// The same tables with their registers in `state`.
    #[must_use]
    pub fn with_state(self, state: Arc<dyn StateStore>) -> Self {
        Self { state, ..self }
    }

    pub(super) fn marker_key(&self, name: &str) -> String {
        // ALLOC: one key.
        format!("{}geospatial/ip2geo/{name}/marker", self.base)
    }

    pub(super) fn key(&self, name: &str, version: &str, leaf: &str) -> String {
        // ALLOC: one key.
        format!("{}geospatial/ip2geo/{name}/{version}/{leaf}", self.base)
    }

    /// Reads a datasource's marker: one GET. None when it has none.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a store failure or a damaged marker.
    pub fn marker(&self, name: &str) -> Result<Option<Marker>, StoreError> {
        check_segment(name, "name")?;
        // ALLOC: the marker's read buffer, at most 32 KiB.
        let mut buf = vec![0u8; MARKER_BYTES];
        let Some(read) = self.state.read(&self.marker_key(name), &mut buf)? else {
            return Ok(None);
        };
        Marker::decode(buf.get(..read.len).unwrap_or_default()).map(Some)
    }

    /// Opens a datasource's table at its current marker.
    ///
    /// # Errors
    ///
    /// As [`TableStore::marker`].
    pub fn open(&self, name: &str) -> Result<Option<Table>, StoreError> {
        Ok(self.marker(name)?.map(|marker| Table {
            store: Arc::clone(&self.store),
            prefix: self.key(name, &marker.version, ""),
            marker,
            v4: Mutex::new(None),
            v6: Mutex::new(None),
        }))
    }

    /// Builds `version` of `name` from a CSV read twice (`sized` then
    /// `rows`), writes its objects and then swaps the marker to it, so a
    /// failure at any point leaves the version in use as it was.
    ///
    /// # Errors
    ///
    /// A name or version that is not valid, a CSV that does not load, a
    /// store failure, or another publish that swapped the marker first.
    pub fn publish<A: BufRead, B: BufRead>(
        &self,
        name: &str,
        version: &str,
        sized: A,
        rows: B,
    ) -> Result<Marker, StoreError> {
        check_segment(name, "name")?;
        check_segment(version, "version")?;
        let schema = scan(sized).map_err(StoreError::Load)?;
        let failure: RefCell<Option<StoreError>> = RefCell::new(None);
        let counts = [Cell::new(0u32), Cell::new(0u32)];
        let put = |leaf: String, bytes: &[u8]| {
            if failure.borrow().is_some() {
                return;
            }
            let mut buf = [0u8; 8192];
            let result = self.store.put(
                &self.key(name, version, &leaf),
                &mut SliceSource::new(bytes),
                &mut buf,
            );
            if let Err(e) = result {
                *failure.borrow_mut() = Some(e.into());
            }
        };
        let chunk = |slot: usize, family: &str, bytes: &[u8]| {
            let n = counts[slot].get();
            counts[slot].set(n.saturating_add(1));
            put(format!("{family}/rec-{n:08}"), bytes);
        };
        let loaded = build(rows, &schema, &mut |c| chunk(0, "v4", c), &mut |c| {
            chunk(1, "v6", c)
        })
        .map_err(StoreError::Load)?;
        put("v4.idx".into(), &loaded.v4);
        put("v6.idx".into(), &loaded.v6);
        if let Some(e) = failure.into_inner() {
            return Err(e);
        }
        let marker = Marker {
            version: version.to_owned(),
            schema,
            v4_ranges: loaded.v4_ranges,
            v6_ranges: loaded.v6_ranges,
        };
        let previous = self.swap(name, &marker)?;
        // The table is in use. A version it replaced is kept for a grace and
        // deleted by a later reclaim; a failure here leaves it for the next.
        if let Some(old) = previous.filter(|old| old.version != marker.version) {
            let now = super::reclaim::now_millis();
            let _ = self.retire(name, &old, now);
            let _ = self.reclaim(name, now, super::reclaim::GRACE_MILLIS);
        }
        Ok(marker)
    }

    /// Swaps the marker to `marker`, answering the one it replaced.
    fn swap(&self, name: &str, marker: &Marker) -> Result<Option<Marker>, StoreError> {
        let key = self.marker_key(name);
        // ALLOC: the marker's read buffer, at most 32 KiB.
        let mut buf = vec![0u8; MARKER_BYTES];
        let value = marker.encode();
        let read = self.state.read(&key, &mut buf)?;
        let previous = read
            .as_ref()
            .and_then(|r| Marker::decode(buf.get(..r.len).unwrap_or_default()).ok());
        let outcome = match read {
            None => self.state.create(&key, &value)?,
            Some(read) => self.state.swap(&key, read.generation, &value)?,
        };
        match outcome {
            SwapOutcome::Applied(_) => Ok(previous),
            SwapOutcome::Conflict(_) => Err(StoreError::Conflict),
        }
    }
}

/// The records one bucket of a table is answered from.
pub struct Bucket {
    index: Arc<Index>,
    span: Span,
    records: Vec<u8>,
}

impl Bucket {
    /// The bytes it holds.
    pub fn bytes(&self) -> u64 {
        self.records.len() as u64
    }
}

/// A datasource's table at one version.
pub struct Table {
    store: Arc<dyn BlobStore>,
    prefix: String,
    marker: Marker,
    v4: Mutex<Option<Arc<Index>>>,
    v6: Mutex<Option<Arc<Index>>>,
}

impl Table {
    /// The marker the table was opened at.
    pub fn marker(&self) -> &Marker {
        &self.marker
    }

    fn index(&self, family: Family) -> Result<Arc<Index>, StoreError> {
        let (slot, leaf) = match family {
            Family::V4 => (&self.v4, "v4.idx"),
            Family::V6 => (&self.v6, "v6.idx"),
        };
        let mut held = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = held.as_ref() {
            return Ok(Arc::clone(index));
        }
        // ALLOC: the index, INDEX_BYTES, held for the table's life.
        let mut bytes = Vec::with_capacity(INDEX_BYTES);
        let mut scratch = [0u8; 16 * 1024];
        let mut sink = |chunk: &[u8]| -> Result<(), BlobError> {
            bytes.extend_from_slice(chunk);
            Ok(())
        };
        self.store.get(
            &format!("{}{leaf}", self.prefix),
            ByteRange::Full,
            &mut scratch,
            &mut sink,
        )?;
        let index = Arc::new(Index::parse(&bytes)?);
        *held = Some(Arc::clone(&index));
        Ok(index)
    }

    /// The family and bucket an address is in.
    #[must_use]
    pub fn bucket_of(addr: IpAddr) -> (Family, usize) {
        match addr {
            IpAddr::V4(a) => (Family::V4, Family::V4.bucket(u128::from(u32::from(a)))),
            IpAddr::V6(a) => (Family::V6, Family::V6.bucket(u128::from(a))),
        }
    }

    /// The `(field, value)` pairs of the range holding `addr`; none when no
    /// range does. Cold it is the index's GET and a ranged GET for each
    /// chunk the span touches; the index is held after.
    ///
    /// # Errors
    ///
    /// A store failure or a damaged table.
    pub fn lookup(&self, addr: IpAddr) -> Result<Option<Vec<(String, String)>>, StoreError> {
        match self.bucket(addr, u64::MAX)? {
            Some(bucket) => self.find(&bucket, addr),
            None => Ok(None),
        }
    }

    /// Reads the records `addr`'s bucket can be answered from, so that
    /// every address of the bucket is answered by [`Table::find`] without
    /// another read. None when the bucket is bigger than `max_bytes`.
    ///
    /// # Errors
    ///
    /// A store failure or a damaged table.
    pub fn bucket(&self, addr: IpAddr, max_bytes: u64) -> Result<Option<Bucket>, StoreError> {
        let (family, value, dir) = match addr {
            IpAddr::V4(a) => (Family::V4, u128::from(u32::from(a)), "v4"),
            IpAddr::V6(a) => (Family::V6, u128::from(a), "v6"),
        };
        let index = self.index(family)?;
        let layout = index.layout();
        let span = index.span(value);
        let (_, want) = span.bytes(&layout);
        if want > max_bytes {
            return Ok(None);
        }
        let records = if span.len == 0 {
            Vec::new()
        } else {
            self.read_span(&layout, dir, span.first, span.len)?
        };
        Ok(Some(Bucket {
            index,
            span,
            records,
        }))
    }

    /// The `(field, value)` pairs of the range holding `addr` in `bucket`,
    /// which was read for an address of the same bucket.
    ///
    /// # Errors
    ///
    /// A damaged table.
    pub fn find(
        &self,
        bucket: &Bucket,
        addr: IpAddr,
    ) -> Result<Option<Vec<(String, String)>>, StoreError> {
        if bucket.span.len == 0 {
            return Ok(None);
        }
        let value = match addr {
            IpAddr::V4(a) => u128::from(u32::from(a)),
            IpAddr::V6(a) => u128::from(a),
        };
        // The index and the schema must agree on the payload's width.
        if bucket.index.layout().payload != self.marker.schema.payload_len() {
            return Err(TableError::Corrupt("the index and the marker disagree".into()).into());
        }
        let Some(payload) = bucket.index.find(value, bucket.span, &bucket.records)? else {
            return Ok(None);
        };
        let pairs = self.marker.schema.decode(payload)?;
        // ALLOC: one pair a field of one record.
        Ok(Some(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        ))
    }

    fn read_span(
        &self,
        layout: &Layout,
        dir: &str,
        first: u64,
        len: u64,
    ) -> Result<Vec<u8>, StoreError> {
        let per = layout.records_per_chunk() as u64;
        let width = layout.record_len() as u64;
        let end = first.saturating_add(len);
        // ALLOC: the span's records, a few chunks at most.
        let mut out = Vec::new();
        let mut at = first;
        while at < end {
            let chunk = at / per;
            let stop = end.min(chunk.saturating_add(1).saturating_mul(per));
            let start_byte = (at - chunk.saturating_mul(per)).saturating_mul(width);
            let want = (stop - at).saturating_mul(width);
            let mut scratch = [0u8; 16 * 1024];
            let before = out.len();
            let mut sink = |bytes: &[u8]| -> Result<(), BlobError> {
                out.extend_from_slice(bytes);
                Ok(())
            };
            self.store.get(
                &format!("{}{dir}/rec-{chunk:08}", self.prefix),
                ByteRange::From {
                    start: start_byte,
                    len: want,
                },
                &mut scratch,
                &mut sink,
            )?;
            if (out.len() - before) as u64 != want {
                return Err(TableError::Corrupt(
                    "a record chunk is shorter than its index says".into(),
                )
                .into());
            }
            at = stop;
        }
        Ok(out)
    }
}
