//! The ip2geo range table: address ranges with a fixed-width payload, laid
//! out so one lookup reads one small span of one blob.
//!
//! Records are sorted by start address and never overlap. A small index maps
//! the first 16 bits of an address to the records that can hold it, so a
//! lookup reads the index once (at most 256 KiB, then held) and one ranged
//! record span, and a node with the index in memory needs no request for an
//! address in a span it has cached.

mod builder;
mod cidr;
mod csv;
#[cfg(feature = "coordinator")]
mod datasource;
mod index;
mod load;
#[cfg(feature = "coordinator")]
mod reclaim;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod refresh;
#[cfg(feature = "coordinator")]
mod request;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod schedule;
mod schema;
#[cfg(all(feature = "reader", feature = "writer"))]
mod source;
#[cfg(feature = "coordinator")]
mod store;
#[cfg(all(feature = "reader", feature = "writer"))]
mod unpack;

pub use builder::TableBuilder;
#[cfg(feature = "coordinator")]
pub use datasource::{DEFAULT_ENDPOINT, Datasources, Definition, MAX_DATASOURCES, PutError};
pub use index::{Index, Span};
pub use load::{LoadError, Loaded, build, scan};
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub use refresh::{RefreshError, Refreshed, Refresher};
#[cfg(feature = "coordinator")]
pub use request::{DEFAULT_BUDGET_BYTES, DEFAULT_MAX_BUCKETS, RequestGeo};
#[cfg(all(feature = "coordinator", feature = "writer"))]
pub use request::{GeoTables, open_ingest};
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub use schedule::Schedule;
pub use schema::Schema;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use source::{Manifest, SourceError, Verified, download, fetch_manifest};
#[cfg(feature = "coordinator")]
pub use store::{Bucket, Marker, StoreError, Table, TableStore};
#[cfg(all(feature = "reader", feature = "writer"))]
pub use unpack::{Spool, UnpackError};

/// The address family of a table; a datasource holds one table a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// 32-bit addresses.
    V4,
    /// 128-bit addresses.
    V6,
}

impl Family {
    /// Bytes of one address in a record.
    pub const fn addr_len(self) -> usize {
        match self {
            Self::V4 => 4,
            Self::V6 => 16,
        }
    }

    /// The largest address of the family.
    pub const fn max(self) -> u128 {
        match self {
            Self::V4 => u32::MAX as u128,
            Self::V6 => u128::MAX,
        }
    }

    /// Shift that leaves the first 16 bits of an address.
    const fn shift(self) -> u32 {
        match self {
            Self::V4 => 16,
            Self::V6 => 112,
        }
    }

    /// The index bucket of `addr`: its first 16 bits.
    pub(crate) fn bucket(self, addr: u128) -> usize {
        usize::try_from(addr >> self.shift()).unwrap_or(BUCKETS - 1)
    }

    const fn tag(self) -> u8 {
        match self {
            Self::V4 => 4,
            Self::V6 => 6,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            4 => Some(Self::V4),
            6 => Some(Self::V6),
            _ => None,
        }
    }
}

/// The shape of a table's records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The address family.
    pub family: Family,
    /// Bytes of each record's payload.
    pub payload: usize,
}

/// About how many bytes of records one chunk (and one stored object) holds.
pub const CHUNK_BYTES: usize = 1 << 20;

impl Layout {
    /// Records in one chunk: as many as fit [`CHUNK_BYTES`], at least one.
    pub fn records_per_chunk(&self) -> usize {
        CHUNK_BYTES
            .checked_div(self.record_len())
            .unwrap_or(1)
            .max(1)
    }

    /// Bytes of a full chunk.
    pub fn chunk_bytes(&self) -> usize {
        self.records_per_chunk().saturating_mul(self.record_len())
    }

    /// Bytes of one record: start, end and payload.
    pub fn record_len(&self) -> usize {
        self.family
            .addr_len()
            .saturating_mul(2)
            .saturating_add(self.payload)
    }
}

/// The index has one entry per 16-bit prefix, and one more for the end.
pub(crate) const BUCKETS: usize = 1 << 16;

/// Why a table could not be built or read.
#[derive(Debug, PartialEq, Eq)]
pub enum TableError {
    /// A range is out of order, overlaps the one before, ends before it
    /// starts or is outside the family.
    Range(String),
    /// A payload is not the layout's width.
    Payload {
        /// The width the layout names.
        expected: usize,
        /// The width given.
        got: usize,
    },
    /// More records than an index can count.
    TooMany,
    /// Bytes that are not a table's index or records.
    Corrupt(String),
}

impl std::fmt::Display for TableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Range(why) => write!(f, "bad range: {why}"),
            Self::Payload { expected, got } => {
                write!(f, "payload is {got} bytes, the layout holds {expected}")
            }
            Self::TooMany => f.write_str("a table holds at most 4294967295 ranges"),
            Self::Corrupt(why) => write!(f, "corrupt table: {why}"),
        }
    }
}

impl std::error::Error for TableError {}
