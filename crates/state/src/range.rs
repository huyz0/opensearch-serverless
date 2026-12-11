//! The key range a group serves and the split it may be in the middle of
//! (ADR 0906): replicated state outside the registers, changed only by
//! log entries, carried in snapshots and in the replicas' fingerprint.

use std::collections::BTreeSet;

use crate::command::NodeId;
use crate::opcodec::{Cursor, put_str};

/// Most replicas a split names.
pub const MAX_REPLICAS: usize = 9;

/// A fault planted in the range handling, for tests that must see it caught.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RangeBug {
    /// No fault.
    #[default]
    None,
    /// The frozen half still takes writes.
    NoFreeze,
    /// A snapshot leaves the pending split out.
    PendingNotSnapshotted,
}

/// A change of a group's range, as a log entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeOp {
    /// Gives the group its first bounds: the keys `[start, end)`, `end`
    /// unbounded when `None`. Valid once, on a group with no bounds.
    Init {
        /// First key served.
        start: String,
        /// First key not served.
        end: Option<String>,
    },
    /// Starts a split at `at`: the keys from `at` on are frozen and are cut
    /// into group `child` on `replicas`, which must be among this group's
    /// voters.
    Split {
        /// First key of the upper half.
        at: String,
        /// The upper half's group id, never used before.
        child: u64,
        /// The voters that cut and hold the child.
        replicas: Vec<NodeId>,
    },
    /// The child serves: drops the frozen keys and ends this range at the
    /// split key. Nothing happens unless that split is pending.
    Shrink {
        /// The child of the pending split.
        child: u64,
    },
    /// Takes a pending split back and lifts the freeze.
    CancelSplit {
        /// The child of the pending split.
        child: u64,
    },
}

/// A split that has started and not ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// First key of the upper half.
    pub at: String,
    /// The upper half's group id.
    pub child: u64,
    /// The voters that cut the child.
    pub replicas: Vec<NodeId>,
    /// A hash of the frozen registers, which every replica's cut must match.
    pub digest: u64,
    /// How many registers the cut holds.
    pub len: u64,
}

/// The range a group serves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RangeState {
    /// Whether the group has bounds at all.
    pub bounded: bool,
    /// First key served.
    pub start: String,
    /// First key not served; `None` for no end.
    pub end: Option<String>,
    /// The log index of the entry that last changed the bounds.
    pub epoch: u64,
    /// The split in progress.
    pub pending: Option<Pending>,
    /// Every child id this group has named: never named twice.
    pub used: BTreeSet<u64>,
}

impl RangeState {
    /// Whether `key` is outside the bounds.
    #[must_use]
    pub fn outside(&self, key: &str) -> bool {
        self.bounded && (key < self.start.as_str() || self.end.as_deref().is_some_and(|e| key >= e))
    }

    /// Whether `key` is in the part of a pending split that is frozen.
    #[must_use]
    pub fn frozen(&self, key: &str) -> bool {
        self.pending.as_ref().is_some_and(|p| key >= p.at.as_str())
    }

    /// The byte form, for a snapshot.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: one small record per snapshot.
        let mut out = vec![u8::from(self.bounded)];
        put_str(&mut out, self.start.as_bytes());
        match &self.end {
            Some(e) => {
                out.push(1);
                put_str(&mut out, e.as_bytes());
            }
            None => out.push(0),
        }
        out.extend_from_slice(&self.epoch.to_le_bytes());
        match &self.pending {
            Some(p) => {
                out.push(1);
                put_str(&mut out, p.at.as_bytes());
                out.extend_from_slice(&p.child.to_le_bytes());
                out.push(u8::try_from(p.replicas.len()).unwrap_or(u8::MAX));
                for r in &p.replicas {
                    out.extend_from_slice(&r.to_le_bytes());
                }
                out.extend_from_slice(&p.digest.to_le_bytes());
                out.extend_from_slice(&p.len.to_le_bytes());
            }
            None => out.push(0),
        }
        out.extend_from_slice(
            &u32::try_from(self.used.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for u in &self.used {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    /// Reads [`encode`](Self::encode) back; `None` for anything else.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut c = Cursor(bytes);
        let bounded = match c.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let start = String::from_utf8(c.bytes()?.to_vec()).ok()?;
        let end = match c.u8()? {
            0 => None,
            1 => Some(String::from_utf8(c.bytes()?.to_vec()).ok()?),
            _ => return None,
        };
        let epoch = c.u64()?;
        let pending = match c.u8()? {
            0 => None,
            1 => {
                let at = String::from_utf8(c.bytes()?.to_vec()).ok()?;
                let child = c.u64()?;
                let n = usize::from(c.u8()?);
                if n > MAX_REPLICAS {
                    return None;
                }
                let mut replicas = Vec::with_capacity(n);
                for _ in 0..n {
                    replicas.push(c.u64()?);
                }
                Some(Pending {
                    at,
                    child,
                    replicas,
                    digest: c.u64()?,
                    len: c.u64()?,
                })
            }
            _ => return None,
        };
        let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
        if n > c.0.len() / 8 {
            return None;
        }
        let mut used = BTreeSet::new();
        for _ in 0..n {
            used.insert(c.u64()?);
        }
        if bounded && end.as_deref().is_some_and(|e| e <= start.as_str()) {
            return None;
        }
        if pending.as_ref().is_some_and(|p| {
            !bounded
                || p.at.as_str() <= start.as_str()
                || end.as_deref().is_some_and(|e| p.at.as_str() >= e)
        }) {
            return None;
        }
        c.0.is_empty().then_some(Self {
            bounded,
            start,
            end,
            epoch,
            pending,
            used,
        })
    }

    /// Applies `op` at log index `index`, or says why it is refused.
    ///
    /// # Errors
    /// The reason the entry changes nothing (the same on every replica).
    pub fn apply(
        &mut self,
        op: &RangeOp,
        index: u64,
        cut: impl FnOnce(&str) -> (u64, u64),
    ) -> Result<Option<String>, &'static str> {
        match op {
            RangeOp::Init { start, end } => {
                if self.bounded {
                    return Err("the group already has bounds");
                }
                if end.as_deref().is_some_and(|e| e <= start.as_str()) {
                    return Err("an empty range");
                }
                self.bounded = true;
                self.start.clone_from(start);
                self.end.clone_from(end);
                self.epoch = index;
                Ok(None)
            }
            RangeOp::Split {
                at,
                child,
                replicas,
            } => {
                if !self.bounded {
                    return Err("the group has no bounds");
                }
                if self.pending.is_some() {
                    return Err("a split is already pending");
                }
                if at.as_str() <= self.start.as_str()
                    || self.end.as_deref().is_some_and(|e| at.as_str() >= e)
                {
                    return Err("the split key is not inside the range");
                }
                if self.used.contains(child) {
                    return Err("the child id was used");
                }
                let distinct = replicas.iter().collect::<BTreeSet<_>>().len();
                if replicas.is_empty()
                    || replicas.len() > MAX_REPLICAS
                    || distinct != replicas.len()
                {
                    return Err("bad replicas for a split");
                }
                let (digest, len) = cut(at);
                self.used.insert(*child);
                self.pending = Some(Pending {
                    at: at.clone(),
                    child: *child,
                    replicas: replicas.clone(),
                    digest,
                    len,
                });
                Ok(None)
            }
            RangeOp::Shrink { child } => match &self.pending {
                Some(p) if p.child == *child => {
                    let at = p.at.clone();
                    self.end = Some(at.clone());
                    self.epoch = index;
                    self.pending = None;
                    Ok(Some(at))
                }
                _ => Ok(None),
            },
            RangeOp::CancelSplit { child } => match &self.pending {
                Some(p) if p.child == *child => {
                    self.pending = None;
                    Ok(None)
                }
                _ => Err("no such split is pending"),
            },
        }
    }
}
