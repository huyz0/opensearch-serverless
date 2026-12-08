//! The pending repairs register (docs/specs/ebs-repair): the holders lost
//! without a drain whose records are not cleared yet, so a repair
//! coordinator that starts later still finds them.
//!
//! New in the Rust node; the Java shell never reads it. Key
//! `{base}cluster/holdings/pending`, beside the per-node records (no node
//! id can name it: records are under `v2/`). The value is the line `v1`,
//! then one line an entry, `<node id> <ephemeral id> <dead since>`, in node
//! id byte order, at most one an id.

use std::fmt::Write;

use crate::error::{FormatError, corrupt};
use crate::holdings::check_ephemeral;
use crate::members::{check_base, check_node_id};

const WHAT: &str = "pending repairs";
const HEADER: &str = "v1";

/// The most entries the register holds; past it an add waits.
pub const MAX_PENDING: usize = 1024;

/// One holder lost without a drain.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PendingRepair {
    /// The lost node.
    pub node_id: String,
    /// Its process whose lease ran out.
    pub ephemeral_id: String,
    /// When that lease ran out, epoch milliseconds.
    pub dead_since: i64,
}

/// The key of the pending repairs register.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in `/`.
pub fn pending_repairs_key(base: &str) -> Result<String, FormatError> {
    check_base(base).map_err(|_| corrupt(WHAT, "a base is empty or ends in '/'"))?;
    // ALLOC: one key.
    Ok(format!("{base}cluster/holdings/pending"))
}

/// Reads the register's value: the entries in node id order.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for another header, a malformed line, a bad
/// id, entries out of order or repeated, or more than [`MAX_PENDING`].
pub fn decode_pending_repairs(bytes: &[u8]) -> Result<Vec<PendingRepair>, FormatError> {
    let text = std::str::from_utf8(bytes).map_err(|_| corrupt(WHAT, "not UTF-8"))?;
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(corrupt(WHAT, "the first line is v1"));
    }
    // ALLOC: one entry a line, at most MAX_PENDING.
    let mut entries: Vec<PendingRepair> = Vec::new();
    for line in lines {
        if entries.len() >= MAX_PENDING {
            return Err(corrupt(WHAT, "more than 1024 entries"));
        }
        let mut parts = line.split(' ');
        let (Some(node), Some(ephemeral), Some(since), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(corrupt(
                WHAT,
                "an entry is a node id, an ephemeral id and a time",
            ));
        };
        check_node_id(node)?;
        check_ephemeral(ephemeral)?;
        let dead_since = since
            .parse::<i64>()
            .map_err(|_| corrupt(WHAT, "a time is a whole number"))?;
        if entries
            .last()
            .is_some_and(|last| last.node_id.as_str() >= node)
        {
            return Err(corrupt(WHAT, "entries are in node id order, one an id"));
        }
        entries.push(PendingRepair {
            // ALLOC: one entry's ids.
            node_id: node.to_owned(),
            // ALLOC: as above.
            ephemeral_id: ephemeral.to_owned(),
            dead_since,
        });
    }
    Ok(entries)
}

/// The register's value for `entries`, which must be in node id order with
/// one an id, each with ids [`check_node_id`] and [`check_ephemeral`] accept.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for entries out of order or repeated, a bad id,
/// or more than [`MAX_PENDING`].
pub fn encode_pending_repairs(entries: &[PendingRepair]) -> Result<String, FormatError> {
    if entries.len() > MAX_PENDING {
        return Err(corrupt(WHAT, "more than 1024 entries"));
    }
    // ALLOC: one register value, at most MAX_PENDING lines of bounded ids.
    let mut value = String::with_capacity(entries.len().saturating_mul(64).saturating_add(3));
    value.push_str(HEADER);
    value.push('\n');
    let mut previous: Option<&str> = None;
    for entry in entries {
        check_node_id(&entry.node_id)?;
        check_ephemeral(&entry.ephemeral_id)?;
        if previous.is_some_and(|p| p >= entry.node_id.as_str()) {
            return Err(corrupt(WHAT, "entries are in node id order, one an id"));
        }
        previous = Some(&entry.node_id);
        let _ = writeln!(
            value,
            "{} {} {}",
            entry.node_id, entry.ephemeral_id, entry.dead_since
        );
    }
    Ok(value)
}
