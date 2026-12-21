//! A writer's gate settings and what its gates did.

use std::sync::atomic::{AtomicI64, AtomicU64};
use std::time::Duration;

use oss_cluster::copies::CopyRule;

/// Whether and how a writer asks holders before it publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No gate: nothing is asked.
    Off,
    /// Holders are asked and answers counted, and the commit is swapped
    /// whatever they answered.
    Observe,
    /// A commit is swapped only when enough holders confirmed it.
    Enforce,
}

/// The gate's settings.
#[derive(Clone, Copy, Debug)]
pub struct GateConfig {
    /// Off, observe or enforce.
    pub mode: Mode,
    /// How many copies, in how many zones.
    pub rule: CopyRule,
    /// The longest one commit's confirmations may take before the time a
    /// holder's bytes take at `rate`.
    pub deadline: Duration,
    /// The holders' copy pace, bytes a second, 0 unpaced: a holder sent
    /// more bytes is waited for longer (docs/specs/ebs-confirm-timeout).
    pub rate: u64,
    /// Warm spares a commit asks besides the holders the rule counts, best
    /// effort, at most [`super::MAX_SPARES`].
    pub spare: usize,
}

/// What the gates did, since the node started.
#[derive(Debug, Default)]
pub struct GateStats {
    /// Commits asked about.
    pub commits: AtomicU64,
    /// Confirm calls made.
    pub calls: AtomicU64,
    /// Commits with enough copies.
    pub enough: AtomicU64,
    /// Commits short of copies.
    pub short: AtomicU64,
    /// Commits a holder answered stale.
    pub stale: AtomicU64,
    /// Whole lists sent again after `NeedWhole` or mixed processes.
    pub resent_whole: AtomicU64,
    /// Holders not asked because no call slot freed up in time.
    pub busy: AtomicU64,
    /// Holders asked in a second round.
    pub substitutes: AtomicU64,
    /// Readiness checks the fleet could not meet.
    pub infeasible: AtomicU64,
    /// When a commit last warned that it found too few holders, in
    /// milliseconds; 0 never.
    pub infeasible_warned_at: AtomicI64,
    /// Commits short or stale in observe mode, swapped anyway.
    pub observed_short: AtomicU64,
    /// Releases sent to holders a published commit did not ask
    /// (docs/specs/ebs-disk-weights).
    pub released: AtomicU64,
    /// Asks sent again without the deadline and the bulk mark to a holder
    /// that could not read them (docs/specs/ebs-recopy-time).
    pub older_asks: AtomicU64,
    /// Spares asked (docs/specs/ebs-recopy-time).
    pub spares: AtomicU64,
    /// Spares that confirmed.
    pub spares_confirmed: AtomicU64,
    /// Spares not asked: the node's spare budget was spent, or no thread
    /// started.
    pub spares_skipped: AtomicU64,
    /// Writer's own copies kept, for shards on node disks
    /// (docs/specs/ebs-accept).
    pub own_kept: AtomicU64,
    /// Writer's own copies not kept: no keeper or source yet, or the keep
    /// failed; each refused its publish.
    pub own_refused: AtomicU64,
    /// Releases of the writer's own sets below a published commit, and of
    /// its own set before a retake over the same generation.
    pub own_released: AtomicU64,
    /// Writer's own copies kept while this node drains: kept as the source
    /// holders copy from, never counted (also in `own_kept`).
    pub own_uncounted: AtomicU64,
    /// Commits successors kept from holders before opening a shard on node
    /// disks.
    pub taken_kept: AtomicU64,
    /// Such keeps refused; each refused its open.
    pub taken_refused: AtomicU64,
    /// Takes' claims of a shard's register asked (docs/specs/metadata-on-state
    /// AC-51), whatever their verdict.
    pub claims: AtomicU64,
    /// Commits kept the same way for a hand-over's standby, before the
    /// shard was handed here.
    pub standby_kept: AtomicU64,
    /// Such keeps refused; each left the prepare with no standby.
    pub standby_refused: AtomicU64,
    /// Holders of an `ebs` commit whose sources held none of its files
    /// (`NoPeerCopy`), or that no source could be named for: not cooled.
    pub no_source: AtomicU64,
    /// Microseconds spent confirming, summed.
    pub micros: AtomicU64,
}

impl GateConfig {
    /// `self` with what `source` (the cluster register) names: the mode,
    /// the copies and zones (zones capped at the copies), the timeout and
    /// the holders' pace (`indices.replication.max_bytes_per_sec`). Each
    /// value its setting refuses keeps the one in force, but the pace,
    /// which reads a refused value as its default, as the holder does.
    #[must_use]
    pub fn followed(self, source: &dyn oss_types::settings::Source) -> Self {
        use crate::copies_setting::{
            CONFIRM_TIMEOUT_MILLIS, MIN_COPIES, MIN_ZONES, PUBLISH_GATE, SPARE,
        };
        let mode = match PUBLISH_GATE.get(source) {
            Ok("off") => Mode::Off,
            Ok("observe") => Mode::Observe,
            Ok("enforce") => Mode::Enforce,
            _ => self.mode,
        };
        // Each value on its own: one refused keeps its own in force only.
        let copies = MIN_COPIES
            .get(source)
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(self.rule.min_copies());
        let zones = MIN_ZONES
            .get(source)
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(self.rule.min_zones());
        let rule = CopyRule::new(copies, zones.min(copies)).unwrap_or(self.rule);
        let deadline = CONFIRM_TIMEOUT_MILLIS
            .get(source)
            .ok()
            .and_then(|n| u64::try_from(n).ok())
            .map_or(self.deadline, Duration::from_millis);
        // The holders' pace, read as they read it.
        let rate = crate::copy_tuning::Tuning::read(source).replication;
        let spare = SPARE
            .get(source)
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .map_or(self.spare, |n| n.min(super::MAX_SPARES));
        Self {
            mode,
            rule,
            deadline,
            rate,
            spare,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn start() -> GateConfig {
        GateConfig {
            mode: Mode::Enforce,
            rule: CopyRule::new(2, 2).expect("rule"),
            deadline: Duration::from_secs(10),
            rate: 0,
            spare: 0,
        }
    }

    fn register(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    // docs/specs/ebs-settings AC-3
    #[test]
    fn a_running_gate_follows_the_register_and_keeps_what_it_refuses() {
        let set = register(&[
            ("serverless.copies.publish_gate", "observe"),
            ("serverless.copies.min", "3"),
            ("serverless.copies.min_zones", "5"),
            ("serverless.copies.confirm_timeout_millis", "250"),
        ]);
        let followed = start().followed(&set);
        assert_eq!(followed.mode, Mode::Observe);
        assert_eq!(
            (followed.rule.min_copies(), followed.rule.min_zones()),
            (3, 3),
            "zones capped at the copies"
        );
        assert_eq!(followed.deadline, Duration::from_millis(250));
        let removed = followed.followed(&register(&[]));
        assert_eq!(removed.mode, Mode::Off, "a removed key is its default");
        assert_eq!(
            (removed.rule.min_copies(), removed.rule.min_zones()),
            (2, 2)
        );
        let bad = register(&[
            ("serverless.copies.publish_gate", "always"),
            ("serverless.copies.min", "0"),
            ("serverless.copies.confirm_timeout_millis", "60001"),
        ]);
        let kept = start().followed(&bad);
        assert_eq!(kept.mode, Mode::Enforce);
        assert_eq!((kept.rule.min_copies(), kept.rule.min_zones()), (2, 2));
        assert_eq!(kept.deadline, Duration::from_secs(10));
        // One refused value keeps only its own: the valid one is taken.
        let one_bad = register(&[
            ("serverless.copies.min", "3"),
            ("serverless.copies.min_zones", "9"),
        ]);
        let partly = start().followed(&one_bad);
        assert_eq!((partly.rule.min_copies(), partly.rule.min_zones()), (3, 2));
        // Off and back: the mode follows each way.
        let off = start().followed(&register(&[("serverless.copies.publish_gate", "off")]));
        assert_eq!(off.mode, Mode::Off);
        let on = off.followed(&register(&[("serverless.copies.publish_gate", "enforce")]));
        assert_eq!(on.mode, Mode::Enforce);
    }

    // docs/specs/ebs-confirm-timeout AC-8
    #[test]
    fn the_gate_reads_the_holders_pace_as_they_read_it() {
        let mib = 1_u64 << 20;
        assert_eq!(start().followed(&register(&[])).rate, 128 * mib, "default");
        let own = register(&[("indices.replication.max_bytes_per_sec", "40mb")]);
        assert_eq!(start().followed(&own).rate, 40 * mib);
        let recovery = register(&[
            ("indices.replication.max_bytes_per_sec", "-1"),
            ("indices.recovery.max_bytes_per_sec", "1gb"),
        ]);
        assert_eq!(
            start().followed(&recovery).rate,
            1 << 30,
            "-1 takes recovery"
        );
        let unpaced = register(&[("indices.recovery.max_bytes_per_sec", "0")]);
        assert_eq!(
            start().followed(&unpaced).rate,
            0,
            "unpaced extends nothing"
        );
        let refused = register(&[("indices.replication.max_bytes_per_sec", "fast")]);
        assert_eq!(start().followed(&refused).rate, 128 * mib, "as the holder");
    }
}
