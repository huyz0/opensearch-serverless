//! Commit staging: a routine publish keeps its manifest instead of swapping
//! the register, and the register is written as a checkpoint.
//!
//! Ported from `CommitStaging` (huyz0/OpenSearch `feature/serverlessshell`).
//! What is staged is never the only home of a record: the node trims its
//! write log only behind a register write.

use std::collections::BTreeMap;
use std::time::Duration;

use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, Source};

use super::register::Known;
use crate::boot_clock::BootInstant;
use crate::pack::SWAP_DEADLINE_MILLIS;

/// `serverless.wal.node_log.commits.staging`: routine publishes keep their
/// manifest and write the register at a checkpoint. Default `true`.
pub const STAGING: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.commits.staging",
    true,
    Scope::Node,
    "A routine publish uploads its files but keeps its manifest, and the shard's register is \
     written once a checkpoint age: one request fewer on every publish between. A successor \
     replays up to a checkpoint age more of the write log.",
);

/// The default checkpoint age, a minute.
pub const DEFAULT_CHECKPOINT_MILLIS: i64 = 60_000;

/// `serverless.wal.node_log.commits.checkpoint_millis`: how old the oldest
/// staged commit gets before the register is written. Default 60,000. A
/// cluster setting a running node follows, not a variable.
pub const CHECKPOINT_MILLIS: LongSetting = LongSetting::new(
    "serverless.wal.node_log.commits.checkpoint_millis",
    DEFAULT_CHECKPOINT_MILLIS,
    MIN_STAGED_MILLIS as i64,
    MAX_STAGED_MILLIS as i64,
    Scope::Node,
    "With commit staging on, how old the oldest staged commit gets before the shard's register \
     is written, in milliseconds: at least two commit periods and 1,000, at most half the pack \
     deadline. Read from the cluster register while the node runs.",
)
.dynamic();

/// `serverless.wal.node_log.commits.logged`: each staged commit joins the node
/// log under the shard's commit key. Default `true`; only with staging.
pub const LOGGED: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.commits.logged",
    true,
    Scope::Node,
    "With commit staging on, each staged commit joins the node's write log, riding a window \
     that is open anyway, so a successor can open from it instead of the older register.",
);

/// `serverless.wal.node_log.commits.open_from_logged`: a successor opens a
/// shard from the newest commit its predecessor logged, when that is newer than
/// the register and its packs are still named. Default `true`; only with `logged`.
pub const OPEN_FROM_LOGGED: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.commits.open_from_logged",
    true,
    Scope::Node,
    "With logged commits on, a node taking over a shard restores the newest commit its \
     predecessor logged instead of the older one in the register, replays only what that commit \
     lacks, and writes the commit to the register: a takeover replays up to a checkpoint age \
     less of the log.",
);

/// `serverless.wal.node_log.commits.pressure_flush`: with staging on, a
/// shard whose kept tail nears its bound has its staged commit written (or
/// is published in full) at the next publish pass, whatever the checkpoint
/// age. A cluster setting a running node follows.
pub const PRESSURE_FLUSH: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.commits.pressure_flush",
    false,
    Scope::Node,
    "With commit staging on, a shard whose records kept for readers pass three quarters of the \
     keep's bound has its register written at the next publish pass instead of at its \
     checkpoint age, so the keep lets them go before it drops any. One register write a fill, \
     for such shards only. Read from the cluster register while the node runs.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    STAGING.setting(),
    CHECKPOINT_MILLIS.setting(),
    PRESSURE_FLUSH.setting(),
    LOGGED.setting(),
    OPEN_FROM_LOGGED.setting(),
];

/// The longest a commit may stay staged: half the pack deadline, so a slow
/// store or renewal still writes it in time.
pub const MAX_STAGED_MILLIS: u64 = SWAP_DEADLINE_MILLIS / 2;

/// The shortest a commit may stay staged, whatever the commit period.
pub const MIN_STAGED_MILLIS: u64 = 1_000;

/// The shortest a commit may stay staged, in commit periods.
pub const MIN_COMMIT_PERIODS: u64 = 2;

/// Checks a checkpoint age against the commit period: at least
/// [`MIN_COMMIT_PERIODS`] periods and [`MIN_STAGED_MILLIS`], at most
/// [`MAX_STAGED_MILLIS`].
///
/// # Errors
///
/// Why not, as the shell words it.
pub fn check(checkpoint_millis: u64, commit_period_millis: u64) -> Result<(), String> {
    let least = MIN_STAGED_MILLIS.max(MIN_COMMIT_PERIODS.saturating_mul(commit_period_millis));
    if least > MAX_STAGED_MILLIS {
        // ALLOC: error path; one message.
        return Err(format!(
            "the commit period of {commit_period_millis} ms leaves no checkpoint age: it must be \
             at least {MIN_COMMIT_PERIODS} commit periods and at most {MAX_STAGED_MILLIS} ms"
        ));
    }
    if checkpoint_millis < least || checkpoint_millis > MAX_STAGED_MILLIS {
        // ALLOC: error path; one message.
        return Err(format!(
            "the checkpoint age must be between {least} ms and {MAX_STAGED_MILLIS} ms, got \
             {checkpoint_millis}"
        ));
    }
    Ok(())
}

/// Whether a commit staged `elapsed` ago is due to be written at `checkpoint`.
pub(super) fn due(elapsed: Duration, checkpoint: Duration) -> bool {
    elapsed >= checkpoint
}

/// What a publisher holds besides the register: the newest staged commit.
#[derive(Debug)]
pub(super) struct Staged {
    /// The manifest as it would be written.
    pub(super) manifest: Vec<u8>,
    /// Every file the commit names.
    pub(super) files: BTreeMap<String, Known>,
    pub(super) term: u64,
    pub(super) writer: String,
    /// When the oldest pack a staged commit names landed, or the first was staged.
    pub(super) oldest: BootInstant,
}

/// The commit switches `source` leaves on that their companion turns off:
/// logging logs staged commits only, and opening opens logged ones only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unmatched {
    /// Logging is on and staging is off.
    pub logged: bool,
    /// Opening from logged commits is on and commits are not logged.
    pub open: bool,
}

/// Which commit switches `source` leaves on without their companion, a
/// switch it does not set or sets to a value its setting refuses taking its
/// default.
#[must_use]
pub fn unmatched(source: &dyn Source) -> Unmatched {
    let on = |setting: &BoolSetting| setting.get(source).unwrap_or(setting.default());
    let staging = on(&STAGING);
    let logged = on(&LOGGED);
    Unmatched {
        logged: logged && !staging,
        open: on(&OPEN_FROM_LOGGED) && !(staging && logged),
    }
}

/// Whether `key` is one of the commit switches [`check_switches`] judges.
#[must_use]
pub fn is_switch(key: &str) -> bool {
    [&STAGING, &LOGGED, &OPEN_FROM_LOGGED]
        .iter()
        .any(|s| s.setting().key == key)
}

/// Refuses settings that leave a commit switch on without its companion, as
/// a settings update would leave them.
///
/// # Errors
///
/// Every switch to turn off with the update, for logging left on without
/// staging or opening left on without logging.
pub fn check_switches(source: &dyn Source) -> Result<(), String> {
    let unmatched = unmatched(source);
    let key = |s: &BoolSetting| s.setting().key;
    let reason = match (unmatched.logged, unmatched.open) {
        (false, false) => return Ok(()),
        // ALLOC: one message, once, on a refused update.
        (true, true) => format!(
            "[{}] and [{}] need [{}]: logging logs staged commits only, and opening opens \
             logged ones only; set [{}] and [{}] to false in the same update",
            key(&LOGGED),
            key(&OPEN_FROM_LOGGED),
            key(&STAGING),
            key(&LOGGED),
            key(&OPEN_FROM_LOGGED)
        ),
        // ALLOC: one message, once, on a refused update.
        (true, false) => format!(
            "[{}] needs [{}]: it logs staged commits only; set [{}] to false in the same update",
            key(&LOGGED),
            key(&STAGING),
            key(&LOGGED)
        ),
        // ALLOC: one message, once, on a refused update.
        (false, true) => format!(
            "[{}] needs [{}]: it opens from logged commits only; set [{}] to false in the same \
             update",
            key(&OPEN_FROM_LOGGED),
            key(&LOGGED),
            key(&OPEN_FROM_LOGGED)
        ),
    };
    Err(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_is_due_at_exactly_the_checkpoint_age() {
        let age = Duration::from_secs(60);
        assert!(!due(age - Duration::from_nanos(1), age));
        assert!(due(age, age));
        assert!(due(age + Duration::from_nanos(1), age));
    }

    #[test]
    fn the_checkpoint_age_has_the_shells_bounds() {
        assert!(check(1_000, 0).is_ok());
        assert!(check(999, 0).is_err());
        assert!(check(MAX_STAGED_MILLIS, 0).is_ok());
        assert!(check(MAX_STAGED_MILLIS + 1, 0).is_err());
        assert!(check(4_000, 2_000).is_ok(), "two commit periods");
        assert!(check(3_999, 2_000).is_err());
        let too_long = MAX_STAGED_MILLIS / MIN_COMMIT_PERIODS + 1;
        assert!(check(MAX_STAGED_MILLIS, too_long).is_err(), "no age fits");
    }

    #[test]
    fn staging_logging_and_opening_default_to_on_with_a_minute() {
        assert!(STAGING.default() && LOGGED.default() && OPEN_FROM_LOGGED.default());
        assert_eq!(CHECKPOINT_MILLIS.default(), 60_000);
        assert!(check(60_000, 5_000).is_ok());
    }

    // docs/specs/dynamic-commit-and-painless-limits AC-10
    #[test]
    fn a_switch_left_on_without_its_companion_is_refused() {
        let key = |s: &BoolSetting| s.setting().key;
        let refused = |pairs: &[(&str, &str)]| check_switches(&pairs).err();
        assert_eq!(refused(&[]), None, "the defaults stand together");
        let staging_off = refused(&[(key(&STAGING), "false")]).expect("refused");
        assert!(
            staging_off.starts_with(
                "[serverless.wal.node_log.commits.logged] and \
                 [serverless.wal.node_log.commits.open_from_logged] need"
            ),
            "both named at once: {staging_off}"
        );
        let staging_and_logged_off =
            refused(&[(key(&STAGING), "false"), (key(&LOGGED), "false")]).expect("refused");
        assert!(
            staging_and_logged_off
                .starts_with("[serverless.wal.node_log.commits.open_from_logged] needs"),
            "{staging_and_logged_off}"
        );
        assert!(is_switch(key(&STAGING)) && is_switch(key(&OPEN_FROM_LOGGED)));
        assert!(!is_switch(CHECKPOINT_MILLIS.setting().key));
        let logged_off = refused(&[(key(&LOGGED), "false")]).expect("refused");
        assert!(
            logged_off.starts_with("[serverless.wal.node_log.commits.open_from_logged] needs"),
            "{logged_off}"
        );
        assert_eq!(
            refused(&[
                (key(&STAGING), "true"),
                (key(&LOGGED), "false"),
                (key(&OPEN_FROM_LOGGED), "false")
            ]),
            None
        );
        assert_eq!(
            refused(&[
                (key(&STAGING), "false"),
                (key(&LOGGED), "false"),
                (key(&OPEN_FROM_LOGGED), "false")
            ]),
            None,
            "all three off"
        );
        assert_eq!(
            unmatched(&[(key(&STAGING), "false")].as_slice()),
            Unmatched {
                logged: true,
                open: true
            }
        );
        assert_eq!(
            unmatched(&[(key(&STAGING), "nope")].as_slice()),
            Unmatched::default(),
            "a refused value takes its default"
        );
    }
}
