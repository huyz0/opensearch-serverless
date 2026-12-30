//! A stock copy's retention leases on its disk, as Java persists them
//! (`RetentionLeases.FORMAT` at 3.10.0, `_state/retention-leases-<n>.st`
//! in the copy's directory, framed as `state_file` says), and the leases a
//! replica holds between the syncs its primary sends.
//!
//! A replica takes the leases a sync or a recovery's operations carry when
//! they supersede the ones it holds (`updateRetentionLeasesOnReplica`) and
//! persists them when they supersede the ones it persisted
//! (`persistRetentionLeases`). A copy opened over its files, or a
//! recovery's once its engine opens for the operations, takes the leases
//! its disk persisted (`loadRetentionLeases`); a file-based recovery first
//! writes its new, empty set over whatever the directory held. A copy promoted or handed a relocation's
//! primary context starts its tracker from them, as Java's primary is the
//! replica's tracker turned primary.

use std::io;
use std::path::Path;

use oss_format::SmileLimits;
use oss_stock_engine::seqno::{RetentionLease, RetentionLeases};
use oss_stock_wire::gateway;
use oss_stock_wire::replication;
use serde_json::Value;

use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::super::shard_actions::refuse;
use super::slot::Slot;
use super::state_file::Format;

/// The largest lease file read: a lease is under a hundred bytes and a
/// shard holds one a copy, besides a few its users add.
const MAX_FILE: u64 = 1 << 20;

/// The lease files.
fn format() -> Format {
    Format {
        prefix: "retention-leases-",
        limits: SmileLimits {
            depth: 4,
            string_bytes: 4096,
            output_bytes: usize::try_from(MAX_FILE).unwrap_or(usize::MAX),
            ..SmileLimits::default()
        },
    }
}

/// The bytes of `leases`' file.
///
/// # Errors
///
/// A set past the largest file.
pub(crate) fn encode(leases: &RetentionLeases) -> Result<Vec<u8>, String> {
    // Written by hand: Java's fields in Java's order.
    let quoted = |text: &str| serde_json::to_string(text).map_err(|e| e.to_string());
    // ALLOC: one document a persisted set, bounded by the largest file.
    let mut json = format!(
        r#"{{"primary_term":{},"version":{},"leases":["#,
        leases.primary_term(),
        leases.version()
    );
    for (n, lease) in leases.leases().iter().enumerate() {
        if n > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            r#"{{"id":{},"retaining_sequence_number":{},"timestamp":{},"source":{}}}"#,
            quoted(lease.id())?,
            lease.retaining_seq_no(),
            lease.timestamp(),
            quoted(lease.source())?
        ));
    }
    json.push_str("]}");
    format().encode(json.as_bytes())
}

/// The leases the file `bytes` holds.
#[cfg(test)]
///
/// # Errors
///
/// A file or document that is not a lease file's.
pub(crate) fn decode(bytes: &[u8]) -> Result<RetentionLeases, String> {
    document(&format().decode(bytes)?)
}

/// The leases of the JSON document `json`, checked as Java's parser checks
/// them.
fn document(json: &[u8]) -> Result<RetentionLeases, String> {
    let document: Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let long = |v: &Value, field: &str| {
        v.get(field)
            .and_then(Value::as_i64)
            // ALLOC: one message a refused file.
            .ok_or_else(|| format!("no [{field}]"))
    };
    let text = |v: &Value, field: &str| {
        v.get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
            // ALLOC: one message a refused file.
            .ok_or_else(|| format!("no [{field}]"))
    };
    let listed = document
        .get("leases")
        .and_then(Value::as_array)
        .ok_or("no [leases]")?;
    // ALLOC: one lease a lease the file holds, bounded by the largest file.
    let mut leases = Vec::with_capacity(listed.len());
    for lease in listed {
        leases.push(RetentionLease::new(
            &text(lease, "id")?,
            long(lease, "retaining_sequence_number")?,
            long(lease, "timestamp")?,
            &text(lease, "source")?,
        )?);
    }
    RetentionLeases::new(
        long(&document, "primary_term")?,
        long(&document, "version")?,
        leases,
    )
}

/// The leases the copy in `dir` persisted last, `None` when it has none.
///
/// # Errors
///
/// The disk, or a newest file that does not read.
pub(crate) fn read(dir: &Path) -> io::Result<Option<RetentionLeases>> {
    format().read(dir, document)
}

/// Persists `leases` as the copy in `dir`'s newest leases and removes the
/// older generations.
///
/// # Errors
///
/// The disk, or a set past the largest file.
pub(crate) fn write(dir: &Path, leases: &RetentionLeases) -> io::Result<()> {
    let bytes = encode(leases).map_err(io::Error::other)?;
    // Each superseding set is a new generation, as Java writes it.
    format().write(dir, &bytes, |_| false)
}

/// The leases a sync or a recovery's operations carry, checked as Java
/// reads them.
///
/// # Errors
///
/// A lease or a set Java's constructors refuse.
pub(crate) fn from_wire(wire: &replication::RetentionLeases) -> Result<RetentionLeases, String> {
    let leases = wire
        .leases
        .iter()
        .map(|l| RetentionLease::new(&l.id, l.retaining_sequence_number, l.timestamp, &l.source))
        // ALLOC: one lease a lease carried, as the request decoded them.
        .collect::<Result<Vec<_>, _>>()?;
    RetentionLeases::new(wire.primary_term, wire.version, leases)
}

/// `lease` as the wire carries it.
pub(crate) fn to_wire(lease: &RetentionLease) -> gateway::RetentionLease {
    gateway::RetentionLease {
        // ALLOC: one lease a lease listed or sent.
        id: lease.id().to_owned(),
        retaining_sequence_number: lease.retaining_seq_no(),
        timestamp: lease.timestamp(),
        source: lease.source().to_owned(),
    }
}

/// `leases` as the wire carries them.
pub(crate) fn set_to_wire(leases: &RetentionLeases) -> replication::RetentionLeases {
    replication::RetentionLeases {
        primary_term: leases.primary_term(),
        version: leases.version(),
        // ALLOC: one lease a lease sent.
        leases: leases.leases().iter().map(to_wire).collect(),
    }
}

/// A replica's retention leases, and the term and version it last
/// persisted (none at first, so the first persist writes).
#[derive(Debug, Default)]
pub(crate) struct Leases {
    current: RetentionLeases,
    persisted: (i64, i64),
}

impl Leases {
    /// The leases the copy in `dir` persisted, or none.
    ///
    /// # Errors
    ///
    /// The disk, or a newest file that does not read.
    pub(super) fn load(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            current: read(dir)?.unwrap_or_default(),
            persisted: (0, 0),
        })
    }

    /// The leases held.
    pub(super) fn current(&self) -> &RetentionLeases {
        &self.current
    }

    /// Takes `leases` when they supersede the ones held.
    pub(super) fn take(&mut self, leases: RetentionLeases) {
        if leases.supersedes(self.current.primary_term(), self.current.version()) {
            self.current = leases;
        }
    }

    /// Persists the leases held in `dir` unless they were already.
    ///
    /// # Errors
    ///
    /// The disk.
    pub(super) fn persist(&mut self, dir: &Path) -> io::Result<()> {
        let (term, version) = self.persisted;
        if !self.current.supersedes(term, version) {
            return Ok(());
        }
        write(dir, &self.current)?;
        self.persisted = (self.current.primary_term(), self.current.version());
        Ok(())
    }
}

/// Persists the leases `held` holds as a replica in its directory.
///
/// # Errors
///
/// The disk, answered as the replica phase's or recovery step's failure.
pub(super) fn persist(held: &mut Slot, shard: &ShardId) -> Result<(), RemoteException> {
    // ALLOC: the copy's path, once a lease set persisted.
    let dir = held.dir().to_path_buf();
    held.leases.persist(&dir).map_err(|e| {
        // ALLOC: one message a lease set not persisted.
        refuse::on(
            refuse::illegal_state(format!("the retention leases were not persisted: {e}")),
            shard,
        )
    })
}

#[cfg(test)]
#[path = "lease_state_tests.rs"]
mod tests;
