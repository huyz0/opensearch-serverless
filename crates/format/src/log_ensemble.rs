//! The ensemble register of a node's quorum write log
//! (docs/specs/ebs-quorum-writer, ADR 0901 Q3): the epochs of the log,
//! who opened each, whether it is closed and where, and the replicas of
//! each fragment.
//!
//! New in the Rust node; the Java shell never reads it. Key
//! `{base}cluster/log-ensembles/<node>`. The value is text:
//!
//! ```text
//! log-ensemble 1
//! floor <epoch>
//! epoch <epoch> <opener hex> open
//! frag <epoch> <first> <node>=<incarnation hex> ...
//! epoch <epoch> <opener hex> closed <L|->
//! ```
//!
//! Epochs ascend and none is above the floor; each epoch's fragments
//! follow its line, their first ordinals ascending. Numbers are at most
//! [`MAX_ENSEMBLE_NUMBER`], as the log's wire carries them.

use std::fmt::Write;

use crate::error::{FormatError, corrupt};
use crate::members::{check_base, check_node_id};

const WHAT: &str = "log ensemble";
const HEADER: &str = "log-ensemble 1";

/// The most epochs the register holds.
pub const MAX_ENSEMBLE_EPOCHS: usize = 64;
/// The most fragments one epoch holds.
pub const MAX_EPOCH_FRAGMENTS: usize = 8;
/// The most replicas one fragment names.
pub const MAX_FRAGMENT_REPLICAS: usize = 3;
/// The longest value the register holds.
pub const MAX_ENSEMBLE_BYTES: usize = 64 << 10;
/// The largest epoch or ordinal the register names: the log's wire range.
pub const MAX_ENSEMBLE_NUMBER: u64 = i64::MAX as u64;

/// Whether an epoch may still be appended to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnsembleState {
    /// Opened, not closed.
    Open,
    /// Closed at its last entry, or `None` for an epoch that holds none.
    Closed(Option<u64>),
}

/// One replica of a fragment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnsembleReplica {
    /// The node holding it.
    pub node_id: String,
    /// Its journal's incarnation id when it was added.
    pub incarnation: [u8; 16],
}

/// A run of an epoch's entries with one replica set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnsembleFragment {
    /// The fragment's first ordinal.
    pub first: u64,
    /// Its replicas, the writer first.
    pub replicas: Vec<EnsembleReplica>,
}

/// One epoch of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnsembleEpoch {
    /// The epoch.
    pub epoch: u64,
    /// The nonce of the attempt that opened it.
    pub opener: [u8; 16],
    /// Open or closed.
    pub state: EnsembleState,
    /// Its fragments, first ordinals ascending.
    pub fragments: Vec<EnsembleFragment>,
}

/// The register's value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogEnsemble {
    /// No epoch at or below it may be opened.
    pub floor: u64,
    /// The epochs still kept, ascending.
    pub epochs: Vec<EnsembleEpoch>,
}

/// The key of `node_id`'s ensemble register.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a bad base or node id.
pub fn log_ensemble_key(base: &str, node_id: &str) -> Result<String, FormatError> {
    check_base(base).map_err(|_| corrupt(WHAT, "a base is empty or ends in '/'"))?;
    check_node_id(node_id)?;
    // ALLOC: one key.
    Ok(format!("{base}cluster/log-ensembles/{node_id}"))
}

/// Reads the register's value.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for another header, a malformed line, numbers
/// out of order or range, a bound passed, or a value past
/// [`MAX_ENSEMBLE_BYTES`].
pub fn decode_log_ensemble(bytes: &[u8]) -> Result<LogEnsemble, FormatError> {
    if bytes.len() > MAX_ENSEMBLE_BYTES {
        return Err(corrupt(WHAT, "the value is over 64 KiB"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| corrupt(WHAT, "not UTF-8"))?;
    // Exactly the bytes encode writes: `\n` after every line, so no value
    // has two spellings.
    let Some(text) = text.strip_suffix('\n') else {
        return Err(corrupt(WHAT, "every line ends in a newline"));
    };
    let mut lines = text.split('\n');
    if lines.next() != Some(HEADER) {
        return Err(corrupt(WHAT, "the first line is `log-ensemble 1`"));
    }
    let floor = match lines.next().and_then(|l| l.strip_prefix("floor ")) {
        Some(n) => number(n)?,
        None => return Err(corrupt(WHAT, "the second line is the floor")),
    };
    let mut ensemble = LogEnsemble {
        floor,
        // ALLOC: one entry a kept epoch, at most MAX_ENSEMBLE_EPOCHS.
        epochs: Vec::new(),
    };
    for line in lines {
        let mut parts = line.split(' ');
        match parts.next() {
            Some("epoch") => {
                let epoch = epoch_line(&mut parts)?;
                if ensemble.epochs.len() >= MAX_ENSEMBLE_EPOCHS {
                    return Err(corrupt(WHAT, "more than 64 epochs"));
                }
                ensemble.epochs.push(epoch);
            }
            Some("frag") => {
                let (epoch, fragment) = fragment_line(&mut parts)?;
                let Some(last) = ensemble.epochs.last_mut().filter(|e| e.epoch == epoch) else {
                    return Err(corrupt(WHAT, "a fragment follows its epoch's line"));
                };
                if last.fragments.len() >= MAX_EPOCH_FRAGMENTS {
                    return Err(corrupt(WHAT, "more than 8 fragments in an epoch"));
                }
                last.fragments.push(fragment);
            }
            _ => return Err(corrupt(WHAT, "a line is an epoch or a fragment")),
        }
    }
    check_log_ensemble(&ensemble)?;
    Ok(ensemble)
}

/// The register's value for `ensemble`.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for epochs out of order or above the floor,
/// fragments out of order, a bound passed, a bad node id, or a value past
/// [`MAX_ENSEMBLE_BYTES`].
pub fn encode_log_ensemble(ensemble: &LogEnsemble) -> Result<String, FormatError> {
    check_log_ensemble(ensemble)?;
    // ALLOC: one register value, at most MAX_ENSEMBLE_BYTES (checked below).
    let mut value = String::with_capacity(256);
    let _ = writeln!(value, "{HEADER}\nfloor {}", ensemble.floor);
    for epoch in &ensemble.epochs {
        let _ = write!(value, "epoch {} {} ", epoch.epoch, hex(&epoch.opener));
        let _ = match epoch.state {
            EnsembleState::Open => writeln!(value, "open"),
            EnsembleState::Closed(Some(l)) => writeln!(value, "closed {l}"),
            EnsembleState::Closed(None) => writeln!(value, "closed -"),
        };
        for fragment in &epoch.fragments {
            let _ = write!(value, "frag {} {}", epoch.epoch, fragment.first);
            for replica in &fragment.replicas {
                let _ = write!(value, " {}={}", replica.node_id, hex(&replica.incarnation));
            }
            value.push('\n');
        }
        if value.len() > MAX_ENSEMBLE_BYTES {
            break;
        }
    }
    if value.len() > MAX_ENSEMBLE_BYTES {
        return Err(corrupt(WHAT, "the value is over 64 KiB"));
    }
    Ok(value)
}

/// Checks the rules both directions keep, all but the byte bound: epochs
/// ascending and none above the floor, fragments ascending, the counts,
/// numbers in range, node ids valid and none twice in a fragment.
///
/// # Errors
///
/// [`FormatError::Corrupt`] naming the rule broken.
pub fn check_log_ensemble(ensemble: &LogEnsemble) -> Result<(), FormatError> {
    in_range(ensemble.floor)?;
    if ensemble.epochs.len() > MAX_ENSEMBLE_EPOCHS {
        return Err(corrupt(WHAT, "more than 64 epochs"));
    }
    let mut previous: Option<u64> = None;
    for epoch in &ensemble.epochs {
        in_range(epoch.epoch)?;
        if previous.is_some_and(|p| p >= epoch.epoch) {
            return Err(corrupt(WHAT, "epochs ascend, one line an epoch"));
        }
        if epoch.epoch > ensemble.floor {
            return Err(corrupt(WHAT, "no epoch is above the floor"));
        }
        previous = Some(epoch.epoch);
        if let EnsembleState::Closed(Some(l)) = epoch.state {
            in_range(l)?;
        }
        if epoch.fragments.len() > MAX_EPOCH_FRAGMENTS {
            return Err(corrupt(WHAT, "more than 8 fragments in an epoch"));
        }
        let mut first: Option<u64> = None;
        for fragment in &epoch.fragments {
            in_range(fragment.first)?;
            if first.is_some_and(|f| f >= fragment.first) {
                return Err(corrupt(WHAT, "fragments' first ordinals ascend"));
            }
            first = Some(fragment.first);
            if fragment.replicas.is_empty() || fragment.replicas.len() > MAX_FRAGMENT_REPLICAS {
                return Err(corrupt(WHAT, "a fragment names 1 to 3 replicas"));
            }
            for (i, replica) in fragment.replicas.iter().enumerate() {
                check_node_id(&replica.node_id)?;
                if fragment
                    .replicas
                    .iter()
                    .take(i)
                    .any(|r| r.node_id == replica.node_id)
                {
                    return Err(corrupt(WHAT, "a fragment names a node once"));
                }
            }
        }
    }
    Ok(())
}

fn epoch_line<'a>(parts: &mut impl Iterator<Item = &'a str>) -> Result<EnsembleEpoch, FormatError> {
    let (Some(epoch), Some(opener), Some(state)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(corrupt(
            WHAT,
            "an epoch line is an epoch, an opener and a state",
        ));
    };
    let state = match (state, parts.next()) {
        ("open", None) => EnsembleState::Open,
        ("closed", Some("-")) => EnsembleState::Closed(None),
        ("closed", Some(l)) => EnsembleState::Closed(Some(number(l)?)),
        _ => return Err(corrupt(WHAT, "a state is `open` or `closed <L|->`")),
    };
    if parts.next().is_some() {
        return Err(corrupt(WHAT, "an epoch line has nothing after its state"));
    }
    Ok(EnsembleEpoch {
        epoch: number(epoch)?,
        opener: unhex(opener)?,
        state,
        // ALLOC: one entry a fragment, at most MAX_EPOCH_FRAGMENTS.
        fragments: Vec::new(),
    })
}

fn fragment_line<'a>(
    parts: &mut impl Iterator<Item = &'a str>,
) -> Result<(u64, EnsembleFragment), FormatError> {
    let (Some(epoch), Some(first)) = (parts.next(), parts.next()) else {
        return Err(corrupt(
            WHAT,
            "a fragment line is an epoch, a first ordinal and replicas",
        ));
    };
    // ALLOC: one entry a replica, at most MAX_FRAGMENT_REPLICAS.
    let mut replicas = Vec::new();
    for part in parts {
        if replicas.len() >= MAX_FRAGMENT_REPLICAS {
            return Err(corrupt(WHAT, "a fragment names 1 to 3 replicas"));
        }
        let Some((node, incarnation)) = part.rsplit_once('=') else {
            return Err(corrupt(WHAT, "a replica is <node>=<incarnation>"));
        };
        check_node_id(node)?;
        replicas.push(EnsembleReplica {
            // ALLOC: one node id.
            node_id: node.to_owned(),
            incarnation: unhex(incarnation)?,
        });
    }
    Ok((
        number(epoch)?,
        EnsembleFragment {
            first: number(first)?,
            replicas,
        },
    ))
}

fn number(text: &str) -> Result<u64, FormatError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(corrupt(WHAT, "a number is decimal digits"));
    }
    if text.len() > 1 && text.starts_with('0') {
        return Err(corrupt(WHAT, "a number has no leading zero"));
    }
    let n = text
        .parse::<u64>()
        .map_err(|_| corrupt(WHAT, "a number is out of range"))?;
    in_range(n)?;
    Ok(n)
}

fn in_range(n: u64) -> Result<(), FormatError> {
    if n > MAX_ENSEMBLE_NUMBER {
        return Err(corrupt(WHAT, "a number is past i64::MAX"));
    }
    Ok(())
}

fn hex(bytes: &[u8; 16]) -> String {
    // ALLOC: 32 hex digits.
    let mut out = String::with_capacity(32);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn unhex(text: &str) -> Result<[u8; 16], FormatError> {
    let bytes = text.as_bytes();
    if bytes.len() != 32 {
        return Err(corrupt(WHAT, "an id is 32 lowercase hex digits"));
    }
    let mut out = [0u8; 16];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let (Some(hi), Some(lo)) = (
            pair.first().copied().and_then(digit),
            pair.get(1).copied().and_then(digit),
        ) else {
            return Err(corrupt(WHAT, "an id is 32 lowercase hex digits"));
        };
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b.wrapping_sub(b'0')),
        b'a'..=b'f' => Some(b.wrapping_sub(b'a').wrapping_add(10)),
        _ => None,
    }
}
