//! The slot map a node last read, and the check every catalog it makes asks
//! before it creates a name (spec `docs/specs/serverless-clusters`, AC-7 and
//! AC-8): a cluster creates a name only in a slot it owns, that does not
//! move, and that it did not gain within `serverless.clusters.gain_pause_seconds`.
//! The check sits at the catalog's create, so it covers an explicit create,
//! an auto-create by a write or a bulk item, an alias create and every
//! derived target, whatever path named the name.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use oss_format::{ORIGINS_KEY, Origins, SELF_KEY, SLOTS_KEY, SlotGate, SlotMap};
use oss_meta::{CreateCheck, MetaError};
use oss_types::settings::{IntSetting, Scope, Setting, Source};

use super::clusters::RETIRE_HOLD;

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

/// `serverless.clusters.max_forwards`: the requests a node sends to other
/// serverless clusters at once; past it a request is answered 429.
pub(crate) const MAX_FORWARDS: IntSetting = IntSetting::new(
    "serverless.clusters.max_forwards",
    64,
    1,
    4_096,
    Scope::Node,
    "Requests a node sends at once to the serverless clusters that own the names they name; past it a request is answered 429.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[GAIN_PAUSE.setting(), MAX_FORWARDS.setting()];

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
    /// A map, this cluster's id and each cluster's origin.
    Map(Arc<Mapped>),
    /// A map is set but does not read with this cluster's id.
    Unread(String),
}

/// What a node read, with the values (slots, self, origins) it was read
/// from.
#[derive(Debug)]
struct Seen {
    held: Held,
    text: [String; 3],
}

/// A map a node follows, with this cluster's id and each cluster's origin.
#[derive(Debug)]
pub(crate) struct Mapped {
    map: SlotMap,
    this: String,
    origins: Origins,
}

impl Mapped {
    /// The map.
    pub(crate) fn map(&self) -> &SlotMap {
        &self.map
    }

    /// This cluster's id.
    pub(crate) fn this(&self) -> &str {
        &self.this
    }

    /// Every other cluster given an origin.
    pub(crate) fn others(&self) -> impl Iterator<Item = &str> {
        self.origins.ids().filter(|id| *id != self.this)
    }

    /// Where cluster `id`'s route nodes answer.
    pub(crate) fn origin(&self, id: &str) -> Option<&str> {
        self.origins.get(id)
    }
}

/// Whether `name` is one every cluster keeps for itself.
pub(crate) fn is_local(name: &str) -> bool {
    name.starts_with('.') && LOCAL_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// The slot map and pause a node follows, set from each register read.
#[derive(Debug)]
pub(crate) struct LiveClusters {
    seen: RwLock<Arc<Seen>>,
    /// The register answered at least once: until then the node cannot
    /// tell whether a map is set, so it creates nothing.
    answered: AtomicBool,
    pause_ms: AtomicU64,
    retire_hold_ms: AtomicU64,
    max_forwards: AtomicUsize,
}

impl Default for LiveClusters {
    fn default() -> Self {
        Self {
            seen: RwLock::new(Arc::new(Seen {
                held: Held::None,
                text: [String::new(), String::new(), String::new()],
            })),
            answered: AtomicBool::new(false),
            pause_ms: AtomicU64::new(pause_ms(GAIN_PAUSE.default())),
            retire_hold_ms: AtomicU64::new(pause_ms(RETIRE_HOLD.default())),
            max_forwards: AtomicUsize::new(usize::try_from(MAX_FORWARDS.default()).unwrap_or(1)),
        }
    }
}

fn pause_ms(seconds: i32) -> u64 {
    u64::try_from(seconds).unwrap_or(0).saturating_mul(1_000)
}

impl LiveClusters {
    /// Follows `held`: its map and id, read again only when they changed.
    pub(crate) fn apply(&self, held: &dyn Source) {
        self.follow(held);
        // After the map is in place: a create that sees the register
        // answered sees what it held.
        self.answered();
    }

    fn follow(&self, held: &dyn Source) {
        if let Ok(seconds) = GAIN_PAUSE.get(held) {
            self.pause_ms.store(pause_ms(seconds), Ordering::Relaxed);
        }
        if let Ok(seconds) = RETIRE_HOLD.get(held) {
            self.retire_hold_ms
                .store(pause_ms(seconds), Ordering::Relaxed);
        }
        if let Ok(most) = MAX_FORWARDS.get(held) {
            self.max_forwards
                .store(usize::try_from(most).unwrap_or(1), Ordering::Relaxed);
        }
        let slots = held.value(SLOTS_KEY).unwrap_or_default();
        let this = held.value(SELF_KEY).unwrap_or_default();
        let origins = held.value(ORIGINS_KEY).unwrap_or_default();
        let seen = self.current();
        if seen.text[0] == slots && seen.text[1] == this && seen.text[2] == origins {
            return;
        }
        let next = if slots.is_empty() {
            Held::None
        } else {
            match (SlotMap::parse(slots), Origins::parse(origins)) {
                // ALLOC: one, and a copy of the id, at a register read that changed them.
                (Ok(map), Ok(origins)) if !this.is_empty() => Held::Map(Arc::new(Mapped {
                    map,
                    this: this.to_owned(),
                    origins,
                })),
                // ALLOC: one message, at a register read that changed the map.
                (Ok(_), Ok(_)) => Held::Unread(format!("[{SELF_KEY}] is not set")),
                // ALLOC: one message, at a register read that changed the map.
                (Ok(_), Err(why)) => Held::Unread(format!("[{ORIGINS_KEY}]: {why}")),
                // ALLOC: one message, at a register read that changed the map.
                (Err(why), _) => Held::Unread(format!("[{SLOTS_KEY}]: {why}")),
            }
        };
        // ALLOC: one, and a copy of each value, at a register read that changed them.
        let next = Arc::new(Seen {
            held: next,
            text: [slots.to_owned(), this.to_owned(), origins.to_owned()],
        });
        *self.seen.write().unwrap_or_else(PoisonError::into_inner) = next;
    }

    /// The register answered a read, whatever it held: a register never
    /// written answers no newer value, and still tells the node no map is
    /// set.
    pub(crate) fn answered(&self) {
        self.answered.store(true, Ordering::Release);
    }

    /// The map requests are routed by: `None` without one, the reason a set
    /// map does not read otherwise.
    pub(crate) fn routing(&self) -> Option<Result<Arc<Mapped>, String>> {
        match &self.current().held {
            Held::None => None,
            // ALLOC: error path; one copy of the reason.
            Held::Unread(why) => Some(Err(why.clone())),
            Held::Map(mapped) => Some(Ok(Arc::clone(mapped))),
        }
    }

    /// Whether a writer here refuses writes into `name`, by the map as last
    /// read: its slot is frozen moving away from this cluster, or another
    /// cluster owns it (a move ended, and a sender's map is behind). `false`
    /// without a map, and while the map does not read: writes go on until
    /// the seal stops them, as on a node whose map lags.
    pub(crate) fn frozen_here(&self, name: &str) -> bool {
        if is_local(name) {
            return false;
        }
        match &self
            .seen
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .held
        {
            Held::Map(mapped) => {
                let placed = mapped.map().place_name(name);
                placed.frozen || placed.owner != mapped.this()
            }
            Held::None | Held::Unread(_) => false,
        }
    }

    /// Whether `name`'s slot is frozen moving away from this cluster, by the
    /// map as last read: the source's index changes wait for the move.
    /// Unlike [`Self::frozen_here`], a slot another cluster owns is not,
    /// so the target's own follow writes go on.
    pub(crate) fn frozen_away(&self, name: &str) -> bool {
        if is_local(name) {
            return false;
        }
        match &self
            .seen
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .held
        {
            Held::Map(mapped) => {
                let placed = mapped.map().place_name(name);
                placed.frozen && placed.owner == mapped.this()
            }
            Held::None | Held::Unread(_) => false,
        }
    }

    /// Whether `name`'s slot is this cluster's and moves to another, frozen
    /// or not, by the map as last read.
    pub(crate) fn moving_away(&self, name: &str) -> bool {
        if is_local(name) {
            return false;
        }
        match &self
            .seen
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .held
        {
            Held::Map(mapped) => {
                let placed = mapped.map().place_name(name);
                placed.target.is_some() && placed.owner == mapped.this()
            }
            Held::None | Held::Unread(_) => false,
        }
    }

    /// How `name`'s slot moves to this cluster, by the map as last read:
    /// `None` when it does not (no map, a map that does not read, or a
    /// slot whose target is not this cluster), else whether it is frozen.
    pub(crate) fn arriving(&self, name: &str) -> Option<bool> {
        if is_local(name) || !self.answered.load(Ordering::Acquire) {
            return None;
        }
        match &self
            .seen
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .held
        {
            Held::Map(mapped) => {
                let placed = mapped.map().place_name(name);
                (placed.target == Some(mapped.this())).then_some(placed.frozen)
            }
            Held::None | Held::Unread(_) => None,
        }
    }

    /// How long after a slot's gained time its old owner may retire a copy:
    /// the hold, and never less than the gain pause with its skew.
    pub(crate) fn retire_hold_ms(&self) -> u64 {
        let pause = self
            .pause_ms
            .load(Ordering::Relaxed)
            .saturating_add(SKEW_MS);
        self.retire_hold_ms.load(Ordering::Relaxed).max(pause)
    }

    /// The requests a node sends to other clusters at once.
    pub(crate) fn max_forwards(&self) -> usize {
        self.max_forwards.load(Ordering::Relaxed).max(1)
    }

    fn current(&self) -> Arc<Seen> {
        Arc::clone(&self.seen.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether `name` may be created here at `now_ms`.
    ///
    /// # Errors
    ///
    /// A name another cluster owns is refused `400`; one in a slot that
    /// moves, was gained within the pause, under a map that does not read,
    /// or before the register first answered, `503`, to be retried.
    pub(crate) fn may_create(&self, name: &str, now_ms: u64) -> Result<(), MetaError> {
        if is_local(name) {
            return Ok(());
        }
        if !self.answered.load(Ordering::Acquire) {
            // ALLOC: error path; one message.
            return Err(retry(format!(
                "this node has not read the cluster settings yet, so [{name}] is not created; retry"
            )));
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
            Held::Map(mapped) => (&mapped.map, &mapped.this),
        };
        let pause = self
            .pause_ms
            .load(Ordering::Relaxed)
            .saturating_add(SKEW_MS);
        match map.gate(name, this, now_ms, pause) {
            SlotGate::Here => Ok(()),
            // ALLOC: error path; one message.
            SlotGate::Elsewhere(_owner) => Err(MetaError::Refused {
                status: 400,
                kind: "illegal_argument_exception",
                reason: elsewhere(name),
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

/// The fixed start of every refusal of a name another serverless cluster
/// holds, whether a path, an item or a create names it. A reason names only
/// what the request named, never a cluster.
pub(crate) const ELSEWHERE: &str =
    "the request names indices that another serverless cluster holds";

/// Whether `name` names one index or alias.
pub(crate) fn concrete(name: &str) -> bool {
    !name.is_empty()
        && name != "_all"
        && !name.starts_with(['-', '_', '<'])
        && !name.contains(['*', '?', ':'])
}

/// The error type a request answers when it names a name whose slot the
/// cluster it was sent to does not own; the sender answers it as a retry.
pub(crate) const MOVED: &str = "serverless_slot_moved_exception";

/// The refusal of `names`, which another serverless cluster holds.
pub(crate) fn elsewhere(names: &str) -> String {
    // ALLOC: error path; one message.
    format!("{ELSEWHERE}: [{names}]; send them in a request of their own")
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

    /// A copy arriving in a move is created in a slot whose target is this
    /// cluster, frozen or not; any other name as [`CreateCheck::check`] says.
    fn check_arriving(&self, name: &str) -> Result<(), MetaError> {
        if self.live.arriving(name).is_some() {
            return Ok(());
        }
        self.check(name)
    }
}

/// The check a node's catalog asks before it changes or deletes a name.
pub(crate) struct FrozenCheck {
    live: Arc<LiveClusters>,
}

impl FrozenCheck {
    /// The check of the map `live` follows.
    pub(crate) fn new(live: Arc<LiveClusters>) -> Self {
        Self { live }
    }
}

impl CreateCheck for FrozenCheck {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        if !self.live.frozen_away(name) {
            return Ok(());
        }
        Err(MetaError::Refused {
            status: 503,
            kind: crate::writer::migrate::moving::FROZEN,
            // ALLOC: error path; one message.
            reason: format!(
                "[{name}] is frozen for a move to another cluster; {}",
                oss_meta::UNTIL_MOVED
            ),
        })
    }
    // A delete is refused from the move's start, not its freeze: a name the
    // target follows must still be there to seal and land, or the target
    // would serve an index deleted here.
    fn check_delete(&self, name: &str) -> Result<(), MetaError> {
        self.check(name)?;
        // Before the settings register first answers, a map may move it.
        let unread = !self.live.answered.load(Ordering::Acquire) && !is_local(name);
        if !unread && !self.live.moving_away(name) {
            return Ok(());
        }
        let why = if unread {
            "is not deleted before this node reads its slot map"
        } else {
            "moves to another cluster and is not deleted meanwhile"
        };
        Err(MetaError::Refused {
            status: 503,
            kind: crate::writer::migrate::moving::FROZEN,
            // ALLOC: error path; one message.
            reason: format!("[{name}] {why}; {}", oss_meta::UNTIL_MOVED),
        })
    }
    fn moves(&self) -> bool {
        // Before the settings register first answers, a map may be set.
        !self.live.answered.load(Ordering::Acquire) || self.live.routing().is_some()
    }
}

#[cfg(test)]
#[path = "clusters_live_tests.rs"]
mod tests;
