//! The bytes this node's transport client exchanges with peers, by zone
//! path and action ([spec](../../../docs/specs/ebs-cost-meter/SPEC.md)):
//! traffic between zones is what the clouds bill in EBS mode.
//!
//! Every peer call passes the client once, so each exchange is counted
//! once, by the node that started it, and a fleet's total is the sum of
//! its nodes'. Counters are atomics; an action takes a slot the first time
//! it is seen, without a lock, and past [`MAX_ACTIONS`] counts under
//! `_other`, so the call path never waits on another call.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use oss_mem::MemoryBudget;
use oss_transport::client::{Client, ClientConfig, ExchangeTap};

/// The most distinct actions counted apart; a node calls a few dozen.
pub const MAX_ACTIONS: usize = 64;
/// The name the actions past [`MAX_ACTIONS`] count under.
pub const OTHER_ACTION: &str = "_other";

/// Where an exchange went, relative to this node's zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Both zones known and the same.
    SameZone,
    /// Both zones known and different: the billed case.
    CrossZone,
    /// Either side declares no zone.
    Unknown,
}

impl Path {
    /// Every path, in a fixed order.
    pub const ALL: [Self; 3] = [Self::SameZone, Self::CrossZone, Self::Unknown];

    /// The path's name in stats.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::SameZone => "same_zone",
            Self::CrossZone => "cross_zone",
            Self::Unknown => "unknown",
        }
    }
}

/// Sent and received bytes of one action on one path.
#[derive(Debug, Default)]
struct Pair {
    sent: AtomicU64,
    received: AtomicU64,
}

/// The tap the client tells of every call's frames.
#[derive(Debug)]
pub struct CostTap {
    zone: Option<Arc<str>>,
    names: [OnceLock<Box<str>>; MAX_ACTIONS],
    /// By path, then action slot; the last slot is `_other`.
    bytes: [[Pair; MAX_ACTIONS + 1]; 3],
}

impl CostTap {
    /// A tap for a node in `zone`.
    #[must_use]
    pub fn new(zone: Option<&str>) -> Self {
        Self {
            zone: zone.map(Arc::from),
            names: std::array::from_fn(|_| OnceLock::new()),
            bytes: std::array::from_fn(|_| std::array::from_fn(|_| Pair::default())),
        }
    }

    /// The path to a peer in `zone`.
    #[must_use]
    pub fn path(&self, zone: Option<&str>) -> Path {
        match (self.zone.as_deref(), zone) {
            (Some(own), Some(peer)) if own == peer => Path::SameZone,
            (Some(_), Some(_)) => Path::CrossZone,
            _ => Path::Unknown,
        }
    }

    /// `action`'s slot: the one holding its name, or a free one it takes,
    /// or `_other`'s.
    fn slot(&self, action: &str) -> usize {
        for (i, name) in self.names.iter().enumerate() {
            match name.get() {
                Some(held) if &**held == action => return i,
                Some(_) => {}
                None => {
                    // ALLOC: one name the first time an action is seen,
                    // at most MAX_ACTIONS a node.
                    let _ = name.set(action.into());
                    if name.get().is_some_and(|held| &**held == action) {
                        return i;
                    }
                }
            }
        }
        MAX_ACTIONS
    }

    fn pair(&self, zone: Option<&str>, action: &str) -> &Pair {
        let path = self.path(zone) as usize;
        &self.bytes[path][self.slot(action)]
    }

    /// Bytes sent and received on `path` for `action`, or for every action
    /// when `None`.
    #[must_use]
    pub fn bytes(&self, path: Path, action: Option<&str>) -> (u64, u64) {
        let row = &self.bytes[path as usize];
        let read = |p: &Pair| {
            (
                p.sent.load(Ordering::Relaxed),
                p.received.load(Ordering::Relaxed),
            )
        };
        match action {
            Some(action) => self
                .names
                .iter()
                .position(|n| n.get().is_some_and(|held| &**held == action))
                .map_or_else(
                    || {
                        if action == OTHER_ACTION {
                            read(&row[MAX_ACTIONS])
                        } else {
                            (0, 0)
                        }
                    },
                    |i| read(&row[i]),
                ),
            None => row.iter().map(read).fold((0, 0), |(s, r), (a, b)| {
                (s.saturating_add(a), r.saturating_add(b))
            }),
        }
    }

    /// The counts as JSON: each path's totals and its actions with bytes.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one stats line a read, a few dozen actions.
        let mut out = String::from("{");
        for (p, path) in Path::ALL.into_iter().enumerate() {
            let (sent, received) = self.bytes(path, None);
            if p > 0 {
                out.push(',');
            }
            // ALLOC: as above.
            out.push_str(&format!(
                "\"{}\":{{\"sent\":{sent},\"received\":{received},\"actions\":{{",
                path.name()
            ));
            let mut first = true;
            let named = self.names.iter().map(|n| n.get().map(|s| &**s));
            for (name, pair) in named.chain([Some(OTHER_ACTION)]).zip(&self.bytes[p]) {
                let (s, r) = (
                    pair.sent.load(Ordering::Relaxed),
                    pair.received.load(Ordering::Relaxed),
                );
                let Some(name) = name.filter(|_| s > 0 || r > 0) else {
                    continue;
                };
                if !first {
                    out.push(',');
                }
                first = false;
                // ALLOC: as above.
                out.push_str(&format!("\"{name}\":{{\"sent\":{s},\"received\":{r}}}"));
            }
            out.push_str("}}");
        }
        out.push('}');
        out
    }
}

impl ExchangeTap for CostTap {
    fn sent(&self, zone: Option<&str>, action: &str, bytes: u64) {
        self.pair(zone, action)
            .sent
            .fetch_add(bytes, Ordering::Relaxed);
    }

    fn received(&self, zone: Option<&str>, action: &str, bytes: u64) {
        self.pair(zone, action)
            .received
            .fetch_add(bytes, Ordering::Relaxed);
    }
}

/// The node's transport client, its exchanges counted by a [`CostTap`] for
/// a node in `zone`; the tap, for node stats.
#[must_use]
pub fn client(zone: Option<&str>, budget: MemoryBudget) -> (Arc<Client>, Arc<CostTap>) {
    let client = Arc::new(Client::new(ClientConfig::default(), budget));
    let tap = Arc::new(CostTap::new(zone));
    client.set_tap(Arc::clone(&tap) as Arc<dyn ExchangeTap>);
    (client, tap)
}

#[cfg(test)]
#[path = "cost_tap_tests.rs"]
mod tests;
