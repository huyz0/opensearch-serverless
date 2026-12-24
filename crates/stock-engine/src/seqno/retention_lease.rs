//! `RetentionLease` and `RetentionLeases`: the history a shard keeps for
//! a peer or a reader, and the versioned set of them a primary syncs to
//! its replicas, with their transport encoding.

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

/// A claim on every operation from a sequence number on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionLease {
    id: String,
    retaining_seq_no: i64,
    timestamp: i64,
    source: String,
}

impl RetentionLease {
    /// A lease, checked as Java's constructor checks it.
    ///
    /// # Errors
    ///
    /// An empty id or source, or a negative sequence number or timestamp.
    pub fn new(
        id: &str,
        retaining_seq_no: i64,
        timestamp: i64,
        source: &str,
    ) -> Result<Self, String> {
        if id.is_empty() {
            return Err("retention lease ID can not be empty".to_owned());
        }
        if retaining_seq_no < 0 {
            return Err(format!(
                "retention lease retaining sequence number [{retaining_seq_no}] out of range"
            ));
        }
        if timestamp < 0 {
            return Err(format!(
                "retention lease timestamp [{timestamp}] out of range"
            ));
        }
        if source.is_empty() {
            return Err("retention lease source can not be empty".to_owned());
        }
        Ok(Self {
            id: id.to_owned(),
            retaining_seq_no,
            timestamp,
            source: source.to_owned(),
        })
    }

    /// The lease's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The first sequence number it retains.
    pub fn retaining_seq_no(&self) -> i64 {
        self.retaining_seq_no
    }

    /// When it was taken or renewed, in milliseconds.
    pub fn timestamp(&self) -> i64 {
        self.timestamp
    }

    /// Who took it.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// The output's bound.
    pub fn write(&self, o: &mut Output<'_>) -> Result<(), WireError> {
        o.string(&self.id)?;
        o.zlong(self.retaining_seq_no)?;
        o.vlong(self.timestamp)?;
        o.string(&self.source)
    }

    /// `RetentionLease(StreamInput)`: unchecked, as Java reads it.
    ///
    /// # Errors
    ///
    /// The bytes break the encoding.
    pub fn read(i: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            id: i.string("retention lease id")?,
            retaining_seq_no: i.zlong("retention lease retaining seq#")?,
            timestamp: i.vlong("retention lease timestamp")?,
            source: i.string("retention lease source")?,
        })
    }
}

/// The leases of one shard, versioned by the primary that wrote them.
/// Equal as Java's are: same term, version and leases, in any order.
#[derive(Debug, Clone, Eq)]
pub struct RetentionLeases {
    primary_term: i64,
    version: i64,
    /// In the order they were added, ids unique.
    leases: Vec<RetentionLease>,
}

impl PartialEq for RetentionLeases {
    fn eq(&self, other: &Self) -> bool {
        self.primary_term == other.primary_term
            && self.version == other.version
            && self.leases.len() == other.leases.len()
            && self.leases.iter().all(|l| other.get(&l.id) == Some(l))
    }
}

impl Default for RetentionLeases {
    /// `RetentionLeases.EMPTY`: term 1, version 0, no lease.
    fn default() -> Self {
        Self {
            primary_term: 1,
            version: 0,
            leases: Vec::new(),
        }
    }
}

impl RetentionLeases {
    /// A set, checked as Java's constructor checks it.
    ///
    /// # Errors
    ///
    /// A term below 1, a negative version, or a repeated id.
    pub fn new(
        primary_term: i64,
        version: i64,
        leases: Vec<RetentionLease>,
    ) -> Result<Self, String> {
        if primary_term <= 0 {
            return Err(format!(
                "primary term must be positive but was [{primary_term}]"
            ));
        }
        if version < 0 {
            return Err(format!("version must be non-negative but was [{version}]"));
        }
        if let Some(dup) = first_duplicate(&leases) {
            return Err(format!("duplicate retention lease ID [{dup}]"));
        }
        Ok(Self {
            primary_term,
            version,
            leases,
        })
    }

    /// The next version of this set, written under `primary_term`, holding
    /// `leases`: what a primary's change makes. Unchecked, as only the
    /// tracker calls it, with leases it checked and ids it kept unique.
    pub(crate) fn next(&self, primary_term: i64, leases: Vec<RetentionLease>) -> Self {
        Self {
            primary_term,
            version: self.version.saturating_add(1),
            leases,
        }
    }

    /// The term of the primary that wrote them.
    pub fn primary_term(&self) -> i64 {
        self.primary_term
    }

    /// Bumped by every change under one term.
    pub fn version(&self) -> i64 {
        self.version
    }

    /// The leases, oldest first.
    pub fn leases(&self) -> &[RetentionLease] {
        &self.leases
    }

    /// Whether a lease has `id`.
    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    /// The lease with `id`.
    pub fn get(&self, id: &str) -> Option<&RetentionLease> {
        self.leases.iter().find(|l| l.id == id)
    }

    /// `supersedes`: written by a newer term, or later under the same one.
    pub fn supersedes(&self, primary_term: i64, version: i64) -> bool {
        self.primary_term > primary_term
            || (self.primary_term == primary_term && self.version > version)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// The output's bound.
    pub fn write(&self, o: &mut Output<'_>) -> Result<(), WireError> {
        o.vlong(self.primary_term)?;
        o.vlong(self.version)?;
        o.count(self.leases.len())?;
        self.leases.iter().try_for_each(|l| l.write(o))
    }

    /// `RetentionLeases(StreamInput)`.
    ///
    /// # Errors
    ///
    /// The bytes break the encoding, or repeat an id.
    pub fn read(i: &mut Input<'_>) -> Result<Self, WireError> {
        let primary_term = i.vlong("retention leases term")?;
        let version = i.vlong("retention leases version")?;
        // A lease is at least four bytes: two empty strings and two numbers.
        let count = i.count(4, "retention leases")?;
        // ALLOC: bounded by the bytes left, a lease taking at least four.
        let mut leases = Vec::with_capacity(count);
        for _ in 0..count {
            leases.push(RetentionLease::read(i)?);
        }
        if first_duplicate(&leases).is_some() {
            return Err(WireError::Malformed {
                what: "retention leases",
                reason: "duplicate retention lease ID",
            });
        }
        Ok(Self {
            primary_term,
            version,
            leases,
        })
    }
}

/// The first id that two leases share. Shards hold a handful of leases.
fn first_duplicate(leases: &[RetentionLease]) -> Option<&str> {
    leases.iter().enumerate().find_map(|(n, l)| {
        leases
            .get(..n)
            .unwrap_or_default()
            .iter()
            .any(|e| e.id == l.id)
            .then_some(l.id.as_str())
    })
}

#[cfg(test)]
#[path = "retention_lease_tests.rs"]
mod tests;
