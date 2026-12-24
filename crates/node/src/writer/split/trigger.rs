//! Splits a unit of an adaptive index once its published bytes pass the
//! size its index, else the cluster, names, while splits are on.
//!
//! The check runs after each publish, on the manifest the publish just
//! wrote: no request. A split it starts runs on its own thread, one on a
//! node at a time; an offer while one runs is dropped, and the next
//! publish offers again. A unit whose split failed is not offered again
//! here for [`BACK_OFF_MILLIS`], doubled after each failure up to
//! [`MAX_BACK_OFF_MILLIS`]. The index is read from the writer's index cache
//! only as it is held, with no request: one not held is not offered.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use oss_cluster::routing::ShardMode;
use oss_format::CommitManifest;
use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, Source};

use super::super::{WriterRole, lock, now_millis};
use super::SplitContext;

/// `serverless.split.enabled`: whether units of adaptive indexes may split
/// in this cluster, by the endpoint or by size. Default `false`: a split
/// holds the unit's writes while it switches, cannot be undone, and a fleet
/// that still runs Java writers does not fence it.
pub const SPLIT_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.split.enabled",
    false,
    Scope::Node,
    "Allow units of adaptive indexes to split into halves.",
)
.dynamic();

/// `serverless.split.max_unit_bytes`: the published bytes past which a
/// unit of an adaptive index splits, for an index that sets none.
pub const SPLIT_MAX_UNIT_BYTES: LongSetting = LongSetting::new(
    "serverless.split.max_unit_bytes",
    30 << 30,
    1 << 10,
    i64::MAX,
    Scope::Node,
    "The published bytes past which a unit of an adaptive index splits in two.",
)
.dynamic();

/// `index.serverless.split.max_unit_bytes`: one index's override of
/// `serverless.split.max_unit_bytes`.
pub const INDEX_SPLIT_MAX_UNIT_BYTES: LongSetting = LongSetting::new(
    "index.serverless.split.max_unit_bytes",
    30 << 30,
    1 << 10,
    i64::MAX,
    Scope::Index,
    "The published bytes past which a unit of this index splits in two, whatever the cluster says.",
)
.dynamic();

/// `serverless.split.hold_millis`: how long a split may hold its unit's
/// writes before its switch; past it, the split is abandoned.
pub const SPLIT_HOLD_MILLIS: LongSetting = LongSetting::new(
    "serverless.split.hold_millis",
    5_000,
    1,
    60_000,
    Scope::Node,
    "Milliseconds a unit split may hold the unit's writes before its switch; past it the split is abandoned.",
)
.dynamic();

/// Every split setting, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    SPLIT_ENABLED.setting(),
    SPLIT_MAX_UNIT_BYTES.setting(),
    INDEX_SPLIT_MAX_UNIT_BYTES.setting(),
    SPLIT_HOLD_MILLIS.setting(),
];

/// How long a unit whose triggered split failed once is not offered again.
pub(super) const BACK_OFF_MILLIS: u64 = 60_000;

/// The longest a unit whose triggered splits keep failing waits.
pub(super) const MAX_BACK_OFF_MILLIS: u64 = 86_400_000;

/// The most units backing off at once; the oldest go first past it.
const MAX_BACK_OFFS: usize = 1_024;

/// The cluster's split settings, as the node's last read of the cluster
/// register set them: what the trigger and the mover read, with no request
/// of their own. Clones share the values.
#[derive(Clone, Debug, Default)]
pub struct SplitSwitch {
    on: Arc<AtomicBool>,
    /// 0 until set: the default then.
    max_bytes: Arc<AtomicU64>,
    /// 0 until set: the default then.
    hold_millis: Arc<AtomicU64>,
}

impl SplitSwitch {
    /// Sets each value from `held`: its value there, or its default when
    /// unset. A value the setting refuses leaves the one in force.
    pub fn apply(&self, held: &dyn Source) {
        if let Ok(on) = SPLIT_ENABLED.get(held) {
            self.on.store(on, Ordering::Relaxed);
        }
        if let Ok(bytes) = SPLIT_MAX_UNIT_BYTES.get(held) {
            let bytes = u64::try_from(bytes).unwrap_or(0);
            self.max_bytes.store(bytes, Ordering::Relaxed);
        }
        if let Ok(millis) = SPLIT_HOLD_MILLIS.get(held) {
            let millis = u64::try_from(millis).unwrap_or(0);
            self.hold_millis.store(millis, Ordering::Relaxed);
        }
    }

    /// Whether splits are on.
    #[must_use]
    pub fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// The cluster's bytes past which a unit splits.
    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        match self.max_bytes.load(Ordering::Relaxed) {
            0 => u64::try_from(SPLIT_MAX_UNIT_BYTES.default()).unwrap_or(u64::MAX),
            bytes => bytes,
        }
    }

    /// How long a split may hold its unit's writes.
    #[must_use]
    pub fn hold(&self) -> std::time::Duration {
        let millis = match self.hold_millis.load(Ordering::Relaxed) {
            0 => u64::try_from(SPLIT_HOLD_MILLIS.default()).unwrap_or(u64::MAX),
            millis => millis,
        };
        std::time::Duration::from_millis(millis)
    }
}

/// What a triggered split runs with, once the node's split route is up.
struct Armed {
    role: Weak<WriterRole>,
    ctx: Arc<SplitContext>,
    switch: SplitSwitch,
}

/// The node's size trigger: off until armed.
#[derive(Default)]
pub(in super::super) struct Trigger {
    armed: OnceLock<Armed>,
    /// A triggered split runs or is starting.
    busy: AtomicBool,
    /// Units whose triggered split failed, by index uuid and unit: until a
    /// time in milliseconds, and how many tries failed in a row.
    failed: Mutex<HashMap<(String, u32), (u64, u32)>>,
}

/// Clears the trigger's busy flag when the split's thread ends, panicking
/// or not.
struct Idle<'a>(&'a AtomicBool);

impl Drop for Idle<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Trigger {
    fn backing_off(&self, uuid: &str, unit: u32, now: u64) -> bool {
        let failed = lock(&self.failed);
        // ALLOC: one key, only while a unit backs off.
        !failed.is_empty()
            && failed
                .get(&(uuid.to_owned(), unit))
                .is_some_and(|(until, _)| *until > now)
    }

    /// Records a failed try: the wait doubles with each failure in a row.
    /// A unit whose wait ended a longest wait ago starts over.
    fn back_off(&self, uuid: &str, unit: u32, now: u64) {
        self.back_off_by(uuid, unit, now, None);
    }

    /// Records a try that cannot succeed soon: the longest wait.
    fn back_off_longest(&self, uuid: &str, unit: u32, now: u64) {
        self.back_off_by(uuid, unit, now, Some(MAX_BACK_OFF_MILLIS));
    }

    fn back_off_by(&self, uuid: &str, unit: u32, now: u64, fixed: Option<u64>) {
        let mut failed = lock(&self.failed);
        failed.retain(|_, (until, _)| until.saturating_add(MAX_BACK_OFF_MILLIS) > now);
        // ALLOC: one key a failed split.
        let key = (uuid.to_owned(), unit);
        let tries = failed.get(&key).map_or(0, |(_, tries)| *tries);
        if !failed.contains_key(&key)
            && failed.len() >= MAX_BACK_OFFS
            && let Some(oldest) = failed
                .iter()
                .min_by_key(|(_, (until, _))| *until)
                .map(|(key, _)| key.clone())
        {
            failed.remove(&oldest);
        }
        let wait = fixed.unwrap_or_else(|| {
            BACK_OFF_MILLIS
                .saturating_mul(1u64.checked_shl(tries).unwrap_or(u64::MAX))
                .min(MAX_BACK_OFF_MILLIS)
        });
        // ALLOC: one entry a failed split, at most MAX_BACK_OFFS.
        failed.insert(key, (now.saturating_add(wait), tries.saturating_add(1)));
    }

    /// Records how a triggered split of `unit` of `uuid` ended: made
    /// (`failed` none), refused because another split ran, one-sided, or
    /// failed otherwise.
    fn after(&self, uuid: &str, unit: u32, failed: Option<&String>, now: u64) {
        match failed {
            None => self.forget(uuid, unit),
            // Another split ran: not this unit's failure.
            Some(reason) if reason == super::mover::RUNNING => {}
            // Its documents will not spread soon: the longest wait.
            Some(reason) if reason.contains(super::reserve::ONE_SIDED) => {
                self.back_off_longest(uuid, unit, now);
            }
            Some(_) => self.back_off(uuid, unit, now),
        }
    }

    /// Forgets a unit's failures: its split was made.
    fn forget(&self, uuid: &str, unit: u32) {
        let mut failed = lock(&self.failed);
        if !failed.is_empty() {
            // ALLOC: one key, only while a unit backs off.
            failed.remove(&(uuid.to_owned(), unit));
        }
    }
}

/// The file lengths a manifest records, summed; none when one is not
/// recorded or the manifest does not parse.
fn published_bytes(manifest: &[u8]) -> Option<u64> {
    CommitManifest::parse(manifest)
        .ok()?
        .files()
        .iter()
        .try_fold(0u64, |total, file| Some(total.saturating_add(file.length?)))
}

impl WriterRole {
    /// Lets publishes start splits of units past their size, with `ctx`,
    /// while `switch` is on. Gives false when armed already.
    pub fn arm_splits(self: &Arc<Self>, ctx: Arc<SplitContext>, switch: SplitSwitch) -> bool {
        self.splits
            .trigger
            .armed
            .set(Armed {
                role: Arc::downgrade(self),
                ctx,
                switch,
            })
            .is_ok()
    }

    /// Offers `unit` of the index `name` of `uuid`, whose publish just wrote
    /// `manifest`, for a split: started on its own thread when the module's
    /// conditions hold.
    pub(in super::super) fn offer_split(&self, name: &str, uuid: &str, unit: u32, manifest: &[u8]) {
        let trigger = &self.splits.trigger;
        let Some(armed) = trigger.armed.get() else {
            return;
        };
        if !armed.switch.on()
            || trigger.busy.load(Ordering::Acquire)
            || self.splits.is_moving(uuid, unit)
        {
            return;
        }
        // The index as writes route it, as the writer's index cache holds
        // it: no request. The mover reads the descriptor before it acts.
        let Some(index) = self.routes.cached(name).filter(|i| i.uuid == uuid) else {
            return;
        };
        let Some(layout) = index.layout.as_deref().filter(|_| !index.quorum_logged) else {
            // An `ebs` unit does not split: no thread is started to refuse it.
            return;
        };
        if layout.mode() != ShardMode::Adaptive
            || layout.pending().is_some()
            || !layout.units().iter().any(|u| u.id == unit)
        {
            return;
        }
        let max = index
            .split_max_bytes
            .unwrap_or_else(|| armed.switch.max_bytes());
        if published_bytes(manifest).is_none_or(|bytes| bytes < max)
            || trigger.backing_off(uuid, unit, now_millis())
            || trigger
                .busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        let role = Weak::clone(&armed.role);
        let ctx = Arc::clone(&armed.ctx);
        let spawned = std::thread::Builder::new()
            // ALLOC: one thread name a triggered split.
            .name("unit-split".to_owned())
            .spawn(move || {
                let Some(role) = role.upgrade() else {
                    return;
                };
                let trigger = &role.splits.trigger;
                let _idle = Idle(&trigger.busy);
                let done = role.split_unit_as(&ctx, &index, unit, true);
                trigger.after(&index.uuid, unit, done.as_ref().err(), now_millis());
            });
        if spawned.is_err() {
            trigger.busy.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use oss_types::settings::Source;

    use super::{SPLIT_MAX_UNIT_BYTES, SplitSwitch, Trigger};

    struct Held(BTreeMap<&'static str, &'static str>);

    impl Source for Held {
        fn value(&self, key: &str) -> Option<&str> {
            self.0.get(key).copied()
        }
    }

    #[test]
    fn the_switch_reads_the_register_and_an_unset_value_is_its_default() {
        let switch = SplitSwitch::default();
        assert!(!switch.on());
        assert_eq!(switch.max_bytes(), 30 << 30, "before any read");
        assert_eq!(switch.hold().as_millis(), 5_000);
        switch.apply(&Held(
            [
                ("serverless.split.enabled", "true"),
                ("serverless.split.max_unit_bytes", "4096"),
                ("serverless.split.hold_millis", "7"),
            ]
            .into(),
        ));
        assert!(switch.on());
        assert_eq!(switch.max_bytes(), 4096);
        assert_eq!(switch.hold().as_millis(), 7);
        switch.apply(&Held([("serverless.split.max_unit_bytes", "12")].into()));
        assert_eq!(switch.max_bytes(), 4096, "under the floor: refused, kept");
        assert!(!switch.on(), "unset: the default, off");
        switch.apply(&Held(BTreeMap::new()));
        assert_eq!(
            switch.max_bytes(),
            u64::try_from(SPLIT_MAX_UNIT_BYTES.default()).expect("positive")
        );
    }

    #[test]
    fn a_failed_unit_backs_off_doubling_and_the_oldest_goes_first_past_the_bound() {
        let trigger = Trigger::default();
        assert!(!trigger.backing_off("u", 0, 0));
        trigger.back_off("u", 0, 1_000);
        assert!(trigger.backing_off("u", 0, 1_000));
        assert!(!trigger.backing_off("u", 1, 1_000), "another unit");
        let once = 1_000 + super::BACK_OFF_MILLIS;
        assert!(!trigger.backing_off("u", 0, once));
        // A second failure in a row waits twice as long.
        trigger.back_off("u", 0, once);
        assert!(trigger.backing_off("u", 0, once + 2 * super::BACK_OFF_MILLIS - 1));
        assert!(!trigger.backing_off("u", 0, once + 2 * super::BACK_OFF_MILLIS));
        for _ in 0..40 {
            trigger.back_off("w", 0, 0);
        }
        assert!(trigger.backing_off("w", 0, super::MAX_BACK_OFF_MILLIS - 1));
        assert!(
            !trigger.backing_off("w", 0, super::MAX_BACK_OFF_MILLIS),
            "capped"
        );
        trigger.forget("w", 0);
        assert!(!trigger.backing_off("w", 0, 0), "a made split forgets");
        trigger.back_off_longest("x", 0, 0);
        assert!(trigger.backing_off("x", 0, super::MAX_BACK_OFF_MILLIS - 1));
        assert!(!trigger.backing_off("x", 0, super::MAX_BACK_OFF_MILLIS));
        trigger.forget("u", 0);
        for n in 0..super::MAX_BACK_OFFS {
            trigger.back_off("v", u32::try_from(n).expect("small"), 2_000 + n as u64);
        }
        assert!(!trigger.backing_off("u", 0, 1_001), "the oldest went first");
        assert!(trigger.backing_off("v", 1, 2_000));
        assert!(super::lock(&trigger.failed).len() <= super::MAX_BACK_OFFS);
    }

    #[test]
    fn a_split_s_end_decides_the_wait() {
        let trigger = Trigger::default();
        let failed = |why: &str| format!("the split of [i][0] failed: {why}");
        trigger.after("u", 0, Some(&failed("a publish failed")), 0);
        assert!(trigger.backing_off("u", 0, super::BACK_OFF_MILLIS - 1));
        assert!(
            !trigger.backing_off("u", 0, super::BACK_OFF_MILLIS),
            "the first wait"
        );
        trigger.after("u", 1, Some(&failed(super::super::reserve::ONE_SIDED)), 0);
        assert!(
            trigger.backing_off("u", 1, super::MAX_BACK_OFF_MILLIS - 1),
            "the longest"
        );
        trigger.after("u", 2, Some(&super::super::mover::RUNNING.to_owned()), 0);
        assert!(
            !trigger.backing_off("u", 2, 0),
            "another split ran: no wait"
        );
        trigger.after("u", 0, None, 0);
        assert!(!trigger.backing_off("u", 0, 0), "made: forgotten");
    }

    #[test]
    fn a_manifest_sums_its_file_lengths_and_none_when_it_does_not_read() {
        let entry = |name, length| oss_format::ManifestEntry {
            name,
            location: "t=1".to_owned(),
            length,
        };
        let manifest = oss_format::encode_manifest(
            1,
            None,
            &[entry("_0.cfs", 3_000), entry("segments_2", 200)],
            -1,
            -1,
        )
        .expect("a manifest");
        assert_eq!(super::published_bytes(&manifest), Some(3_200));
        assert_eq!(super::published_bytes(b"not a manifest"), None);
    }
}
