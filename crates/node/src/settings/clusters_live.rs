//! The slot map a node last read, and the check every catalog it makes asks
//! before it creates a name (spec `docs/specs/serverless-clusters`, AC-7 and
//! AC-8): a cluster creates a name only in a slot it owns, that does not
//! move, and that it did not gain within `serverless.clusters.gain_pause_seconds`.
//! The check sits at the catalog's create, so it covers an explicit create,
//! an auto-create by a write or a bulk item, an alias create and every
//! derived target, whatever path named the name.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use oss_format::{SELF_KEY, SLOTS_KEY, SlotGate, SlotMap};
use oss_meta::{CreateCheck, MetaError};
use oss_types::settings::{IntSetting, Scope, Setting, Source};

/// `serverless.clusters.gain_pause_seconds`: how long a cluster that gained
/// a slot creates nothing in it, so a create already sent to the old owner
/// cannot land after the new owner created the same name. Its floor covers
/// a forwarded write's deadline (300 s) and a register poll.
pub(crate) const GAIN_PAUSE: IntSetting = IntSetting::new(
    "serverless.clusters.gain_pause_seconds",
    330,
    330,
    86_400,
    Scope::Node,
    "Seconds a serverless cluster creates no index in a slot it gained, from the gained time the slot map gives it; at least a forwarded write's deadline and a register poll. Every cluster uses the same register poll interval.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[GAIN_PAUSE.setting()];

/// Added to the pause for clocks that differ between the node that wrote
/// the map and the node reading it.
const SKEW_MS: u64 = 10_000;

/// Dot-prefixed names every cluster keeps for itself: its plugins' and its
/// own system indices, never placed by the map.
const LOCAL_PREFIXES: [&str; 5] = [".plugins-", ".opendistro", ".opensearch", ".tasks", ".ql-"];

/// What a node read of the map.
#[derive(Debug)]
enum Held {
    /// No map: one cluster, every name is its own.
    None,
    /// A map and this cluster's id.
    Map { map: SlotMap, this: String },
    /// A map is set but does not read with this cluster's id.
    Unread(String),
}

/// What a node read, with the values (slots, self) it was read from.
#[derive(Debug)]
struct Seen {
    held: Held,
    text: (String, String),
}

/// The slot map and pause a node follows, set from each register read.
#[derive(Debug)]
pub(crate) struct LiveClusters {
    seen: RwLock<Arc<Seen>>,
    pause_ms: AtomicU64,
}

impl Default for LiveClusters {
    fn default() -> Self {
        Self {
            seen: RwLock::new(Arc::new(Seen {
                held: Held::None,
                text: (String::new(), String::new()),
            })),
            pause_ms: AtomicU64::new(pause_ms(GAIN_PAUSE.default())),
        }
    }
}

fn pause_ms(seconds: i32) -> u64 {
    u64::try_from(seconds).unwrap_or(0).saturating_mul(1_000)
}

impl LiveClusters {
    /// Follows `held`: its map and id, read again only when they changed.
    pub(crate) fn apply(&self, held: &dyn Source) {
        if let Ok(seconds) = GAIN_PAUSE.get(held) {
            self.pause_ms.store(pause_ms(seconds), Ordering::Relaxed);
        }
        let slots = held.value(SLOTS_KEY).unwrap_or_default();
        let this = held.value(SELF_KEY).unwrap_or_default();
        let seen = self.current();
        if seen.text.0 == slots && seen.text.1 == this {
            return;
        }
        let next = if slots.is_empty() {
            Held::None
        } else {
            match SlotMap::parse(slots) {
                Ok(map) if !this.is_empty() => Held::Map {
                    map,
                    // ALLOC: one copy of the id, at a register read that changed it.
                    this: this.to_owned(),
                },
                // ALLOC: one message, at a register read that changed the map.
                Ok(_) => Held::Unread(format!("[{SELF_KEY}] is not set")),
                // ALLOC: one message, at a register read that changed the map.
                Err(why) => Held::Unread(format!("[{SLOTS_KEY}]: {why}")),
            }
        };
        // ALLOC: one, and a copy of each value, at a register read that changed them.
        let next = Arc::new(Seen {
            held: next,
            text: (slots.to_owned(), this.to_owned()),
        });
        *self.seen.write().unwrap_or_else(PoisonError::into_inner) = next;
    }

    fn current(&self) -> Arc<Seen> {
        Arc::clone(&self.seen.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether `name` may be created here at `now_ms`.
    ///
    /// # Errors
    ///
    /// A name another cluster owns is refused `400`; one in a slot that
    /// moves, was gained within the pause, or under a map that does not
    /// read, `503`, to be retried.
    pub(crate) fn may_create(&self, name: &str, now_ms: u64) -> Result<(), MetaError> {
        if name.starts_with('.') && LOCAL_PREFIXES.iter().any(|p| name.starts_with(p)) {
            return Ok(());
        }
        let seen = self.current();
        let (map, this) = match &seen.held {
            Held::None => return Ok(()),
            Held::Unread(why) => {
                // ALLOC: error path; one message.
                return Err(retry(format!(
                    "the slot map this node read does not read ({why}), so [{name}] is not created; retry"
                )));
            }
            Held::Map { map, this, .. } => (map, this),
        };
        let pause = self
            .pause_ms
            .load(Ordering::Relaxed)
            .saturating_add(SKEW_MS);
        match map.gate(name, this, now_ms, pause) {
            SlotGate::Here => Ok(()),
            // ALLOC: error path; one message.
            SlotGate::Elsewhere(owner) => Err(MetaError::Refused {
                status: 400,
                kind: "illegal_argument_exception",
                reason: format!(
                    "[{name}] belongs to serverless cluster [{owner}]; it is not created here"
                ),
            }),
            // ALLOC: error path; one message.
            SlotGate::Moving => Err(retry(format!(
                "[{name}] is in a slot that moves between serverless clusters; it is created once the move ends; retry"
            ))),
            // ALLOC: error path; one message.
            SlotGate::Paused { until_ms } => Err(retry(format!(
                "[{name}] is in a slot this serverless cluster gained; creates start at [{until_ms}] ms; retry"
            ))),
        }
    }
}

fn retry(reason: String) -> MetaError {
    MetaError::Refused {
        status: 503,
        kind: "serverless_slot_unavailable_exception",
        reason,
    }
}

/// The check a node's catalog asks before it creates a name.
pub(crate) struct SlotCheck {
    live: Arc<LiveClusters>,
}

impl SlotCheck {
    /// The check of the map `live` follows.
    pub(crate) fn new(live: Arc<LiveClusters>) -> Self {
        Self { live }
    }
}

impl CreateCheck for SlotCheck {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        self.live.may_create(name, now_ms)
    }
}

#[cfg(test)]
#[path = "clusters_live_tests.rs"]
mod tests;
