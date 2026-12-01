//! The lookups one request makes: each datasource's table opened once, each
//! bucket read once, and no more buckets than the bound.
//!
//! A bulk of thousands of documents with random addresses would otherwise
//! read a bucket for almost every one. The first `max_buckets` distinct
//! buckets (and no more than the byte budget) are read, and an address in any
//! other is answered `Skipped`, which the processor leaves unannotated and
//! [`RequestGeo::skipped`] counts.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::Arc;

use oss_coordinator::ingest::{GeoAnswer, GeoLookup};

use super::{Bucket, Family, Table, TableStore};

/// The default most distinct buckets one request reads.
pub const DEFAULT_MAX_BUCKETS: usize = 64;

/// The most bytes of bucket records one request holds.
pub const DEFAULT_BUDGET_BYTES: u64 = 16 << 20;

type Key = (String, bool, usize);

/// One request's lookups; not shared between requests or threads.
pub struct RequestGeo {
    tables: Arc<TableStore>,
    max_buckets: usize,
    budget: u64,
    opened: RefCell<HashMap<String, Option<Rc<Table>>>>,
    buckets: RefCell<HashMap<Key, Option<Rc<Bucket>>>>,
    held: Cell<u64>,
    skipped: Cell<u64>,
}

impl RequestGeo {
    /// Lookups over `tables` reading at most `max_buckets` distinct buckets.
    #[must_use]
    pub fn new(tables: &Arc<TableStore>, max_buckets: usize) -> Self {
        Self::with_limits(tables, max_buckets, DEFAULT_BUDGET_BYTES)
    }

    /// As [`RequestGeo::new`], holding at most `budget` bytes of records.
    #[must_use]
    pub fn with_limits(tables: &Arc<TableStore>, max_buckets: usize, budget: u64) -> Self {
        Self {
            tables: Arc::clone(tables),
            max_buckets,
            budget,
            // ALLOC: one entry a datasource the request names.
            opened: RefCell::new(HashMap::new()),
            // ALLOC: one entry a bucket the request reads, at most `max_buckets`.
            buckets: RefCell::new(HashMap::new()),
            held: Cell::new(0),
            skipped: Cell::new(0),
        }
    }

    /// The lookups answered `Skipped` so far.
    #[must_use]
    pub fn skipped(&self) -> u64 {
        self.skipped.get()
    }

    fn table(&self, name: &str) -> Result<Option<Rc<Table>>, String> {
        if let Some(held) = self.opened.borrow().get(name) {
            return Ok(held.clone());
        }
        let table = self
            .tables
            .open(name)
            .map_err(|e| e.to_string())?
            .map(Rc::new);
        // ALLOC: one entry a datasource the request names.
        self.opened
            .borrow_mut()
            .insert(name.to_owned(), table.clone());
        Ok(table)
    }
}

impl GeoLookup for RequestGeo {
    fn lookup(&self, datasource: &str, addr: IpAddr) -> Result<GeoAnswer, String> {
        let Some(table) = self.table(datasource)? else {
            // ALLOC: error path; one message.
            return Err(format!("datasource [{datasource}] does not exist"));
        };
        let (family, bucket) = Table::bucket_of(addr);
        // ALLOC: one key a lookup, dropped at its end.
        let key: Key = (datasource.to_owned(), family == Family::V6, bucket);
        let held = self.buckets.borrow().get(&key).cloned();
        let bucket = match held {
            Some(bucket) => bucket,
            None => {
                let read = if self.buckets.borrow().len() >= self.max_buckets {
                    None
                } else {
                    let room = self.budget.saturating_sub(self.held.get());
                    table.bucket(addr, room).map_err(|e| e.to_string())?
                };
                if let Some(b) = &read {
                    self.held.set(self.held.get().saturating_add(b.bytes()));
                }
                let read = read.map(Rc::new);
                // ALLOC: one entry a distinct bucket, at most `max_buckets`.
                self.buckets.borrow_mut().insert(key, read.clone());
                read
            }
        };
        let Some(bucket) = bucket else {
            self.skipped.set(self.skipped.get().saturating_add(1));
            return Ok(GeoAnswer::Skipped);
        };
        Ok(
            match table.find(&bucket, addr).map_err(|e| e.to_string())? {
                Some(pairs) => GeoAnswer::Found(pairs),
                None => GeoAnswer::NotFound,
            },
        )
    }
}

#[cfg(feature = "writer")]
impl crate::ingest_run::RequestLookup for RequestGeo {
    fn skipped(&self) -> u64 {
        RequestGeo::skipped(self)
    }
}

/// Makes a [`RequestGeo`] for each request, over one set of tables.
#[cfg(feature = "writer")]
pub struct GeoTables {
    tables: Arc<TableStore>,
    max_buckets: usize,
}

#[cfg(feature = "writer")]
impl GeoTables {
    /// Lookups over `tables`, each request reading at most `max_buckets` buckets.
    #[must_use]
    pub fn new(tables: Arc<TableStore>, max_buckets: usize) -> Self {
        Self {
            tables,
            max_buckets,
        }
    }
}

#[cfg(feature = "writer")]
impl crate::ingest_run::GeoSource for GeoTables {
    fn request(&self) -> Box<dyn crate::ingest_run::RequestLookup> {
        // ALLOC: one holder a request that runs a pipeline.
        Box::new(RequestGeo::new(&self.tables, self.max_buckets))
    }
}

/// The ingest pipeline set at `base`, with `ip2geo` lookups over the tables
/// at `base` reading at most `max_buckets` buckets a request.
///
/// # Errors
///
/// A base that is not empty and does not end in `/`.
#[cfg(feature = "writer")]
pub fn open_ingest(
    store: &Arc<dyn oss_blob::BlobStore>,
    base: &str,
    buffer_bytes: usize,
    max_buckets: usize,
) -> Result<Arc<crate::ingest_run::IngestPipelines>, String> {
    let tables = Arc::new(TableStore::new(store, base).map_err(|e| e.to_string())?);
    let geo = Arc::new(GeoTables::new(tables, max_buckets));
    crate::ingest_run::IngestPipelines::open_with_geo(store, base, buffer_bytes, geo)
        .map_err(|e| e.to_string())
}
