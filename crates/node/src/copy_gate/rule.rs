//! The rule one shard's round takes (docs/specs/ebs-settings): the
//! index's own count (`index.serverless.copies.min`) or the cluster's, cut
//! at `serverless.copies.max`, in the zones stock's forced awareness names,
//! else `serverless.copies.min_zones`, never more than the copies.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock, PoisonError};

use oss_cluster::copies::CopyRule;
use oss_types::settings::Source;

use super::{CopyGates, GateConfig, Mode, ShardGate};
use crate::copies_setting::{MAX_COPIES, MIN_ZONES};

/// An index's own copy count, by name and uuid, when it sets one; read with
/// no request (the writer's index cache).
pub type IndexCopies = Box<dyn Fn(&str, &str) -> Option<usize> + Send + Sync>;

/// An index's own gate mode, by name and uuid, read with no request (the
/// writer's index cache, docs/specs/ebs-opt-in): `None` when the index is
/// not cached, `Some(None)` when it is and sets no mode.
pub type IndexModes = Box<dyn Fn(&str, &str) -> Option<Option<Mode>> + Send + Sync>;

/// What an index's count is taken under, as the cluster register says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The most copies any index's count is taken at.
    pub cap: usize,
    /// The zones the copies span, before the cut at the copies; `None`
    /// takes the gate config's.
    pub zones: Option<usize>,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            cap: oss_cluster::copies::MAX_COPIES,
            zones: None,
        }
    }
}

/// The stock key forcing the values of `attribute`.
fn forced_key(attribute: &str) -> String {
    // ALLOC: one key a register read.
    let mut key = String::with_capacity(attribute.len().saturating_add(48));
    // A write to a String cannot fail.
    let _ = write!(
        key,
        "cluster.routing.allocation.awareness.force.{attribute}.values"
    );
    key
}

impl Shape {
    /// The shape `source` (the cluster register) names. Zones are the
    /// distinct values `cluster.routing.allocation.awareness.force.<attr>.values`
    /// names for the zone attribute, when it names any, else
    /// `serverless.copies.min_zones`; a refused value takes the default.
    #[must_use]
    pub fn read(source: &dyn Source) -> Self {
        let cap = MAX_COPIES
            .get(source)
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(oss_cluster::copies::MAX_COPIES);
        let attribute = oss_cluster::zones::attribute(source);
        let forced = source.value(&forced_key(attribute)).map(|values| {
            // ALLOC: one name a forced value, bounded by the register's bytes.
            let mut names: Vec<&str> = values
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect();
            names.sort_unstable();
            names.dedup();
            names.len()
        });
        let zones = forced.filter(|n| *n > 0).or_else(|| {
            MIN_ZONES
                .get(source)
                .ok()
                .and_then(|n| usize::try_from(n).ok())
        });
        Self { cap, zones }
    }

    /// The rule of an index whose own count is `index`, under the
    /// cluster's `cluster` rule.
    #[must_use]
    pub fn rule(&self, cluster: CopyRule, index: Option<usize>) -> CopyRule {
        let copies = index
            .unwrap_or(cluster.min_copies())
            .min(self.cap)
            .clamp(1, oss_cluster::copies::MAX_COPIES);
        let zones = self.zones.unwrap_or(cluster.min_zones()).clamp(1, copies);
        CopyRule::new(copies, zones).unwrap_or(cluster)
    }
}

/// The larger of two rules, each count on its own.
fn larger(a: CopyRule, b: CopyRule) -> CopyRule {
    let copies = a.min_copies().max(b.min_copies());
    CopyRule::new(copies, a.min_zones().max(b.min_zones())).unwrap_or(a)
}

/// How the gates of one node take a shard's rule.
#[derive(Default)]
pub(super) struct Rules {
    shape: Mutex<Shape>,
    index: OnceLock<IndexCopies>,
    modes: OnceLock<IndexModes>,
    /// Each index's own spare count, when it sets one.
    pub(super) spares: OnceLock<super::spare::IndexSpares>,
    /// Set for a drain: the config in force when the floor was set, whose
    /// rule a round never goes below, uncut by a later cap or zones.
    floor: OnceLock<GateConfig>,
    /// A drain's most-asked rule, by index uuid and shard: never lowered.
    asked: Mutex<HashMap<String, Vec<(u32, CopyRule)>>>,
}

impl CopyGates {
    /// Puts `shape` in force for the next round.
    pub fn set_shape(&self, shape: Shape) {
        *self
            .rules
            .shape
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = shape;
    }

    /// The shape in force.
    #[must_use]
    pub fn shape(&self) -> Shape {
        *self
            .rules
            .shape
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads each index's own count from `index`; false when set already.
    pub fn set_index_copies(&self, index: IndexCopies) -> bool {
        self.rules.index.set(index).is_ok()
    }

    /// Reads each index's own gate mode from `modes`; false when set already.
    pub fn set_index_modes(&self, modes: IndexModes) -> bool {
        self.rules.modes.set(modes).is_ok()
    }

    /// Whether a publish of shard `uuid` of `index` goes through its copy
    /// gate, with no request: its index's own mode, else the cluster's;
    /// `None` when the index is not cached, for the caller to keep what it
    /// last found, as the shard's gate keeps the mode it learnt.
    #[must_use]
    pub fn resolves_on(&self, index: &str, uuid: &str) -> Option<bool> {
        let own = self.rules.modes.get().map(|modes| modes(index, uuid));
        match own {
            Some(Some(Some(mode))) => Some(mode != Mode::Off),
            Some(None) => None,
            Some(Some(None)) | None => Some(self.config().mode != Mode::Off),
        }
    }

    /// Makes every later round of these gates ask at least the rule of the
    /// config in force now, as it stands (a later cap or zones do not cut
    /// it), and at least what any earlier round asked of the same shard: a
    /// drain's count is never lowered while it runs. False when set already.
    pub fn keep_floor(&self) -> bool {
        self.rules.floor.set(self.config()).is_ok()
    }
}

impl ShardGate {
    /// The settings this shard's check or round takes: the gates' own, with
    /// the index's mode in place of the cluster's when the index sets one.
    /// A cache miss keeps the mode last learnt; an index cached without one
    /// follows the cluster again.
    pub(super) fn config(&self) -> GateConfig {
        let mut config = self.gates.config();
        let named = self
            .gates
            .rules
            .modes
            .get()
            .and_then(|modes| modes(&self.index, &self.uuid));
        let mut known = self.mode.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(named) = named {
            *known = named;
        }
        if let Some(mode) = *known {
            config.mode = mode;
        }
        // A shard on node disks publishes no bucket copy: only a round that
        // confirms copies may let a commit through, whatever the mode (off
        // included: an off gate would swap a manifest naming no object).
        if self.on_disks() {
            config.mode = Mode::Enforce;
        }
        config
    }

    /// Whether the mode this gate last learnt from its index is enforce.
    pub(super) fn enforces_on_its_own(&self) -> bool {
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner) == Some(Mode::Enforce)
    }

    /// The rule this shard's round takes under `config`.
    ///
    /// The index's own count is the one its source names now, else the last
    /// one it named for this gate: a cache miss never lowers it to the
    /// cluster's.
    pub(super) fn rule(&self, config: &GateConfig) -> CopyRule {
        let rules = &self.gates.rules;
        let named = rules
            .index
            .get()
            .and_then(|copies| copies(&self.index, &self.uuid));
        let index = {
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if named.is_some() {
                *known = named;
            }
            *known
        };
        let now = self.gates.shape().rule(config.rule, index);
        let Some(floor) = rules.floor.get() else {
            return now;
        };
        let mut asked = rules.asked.lock().unwrap_or_else(PoisonError::into_inner);
        let shards = match asked.get_mut(self.uuid.as_str()) {
            Some(shards) => shards,
            // ALLOC: one entry an index a drain asked about, at most the
            // shards it holds.
            None => asked.entry(self.uuid.clone()).or_default(),
        };
        match shards.iter_mut().find(|(n, _)| *n == self.shard) {
            Some((_, most)) => {
                *most = larger(*most, now);
                *most
            }
            None => {
                let most = larger(floor.rule, now);
                // ALLOC: one entry a shard a drain asked about.
                shards.push((self.shard, most));
                most
            }
        }
    }
}

/// The index count a shard's gate last learnt.
pub(super) type Known = Mutex<Option<usize>>;

/// The index mode a shard's gate last learnt.
pub(super) type KnownMode = Mutex<Option<Mode>>;
