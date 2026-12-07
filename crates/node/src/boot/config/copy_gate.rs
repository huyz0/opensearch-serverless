//! `OSS_EBS_PUBLISH_AFTER_COPIES`: whether a writer asks holders to keep a
//! commit before it publishes it (docs/specs/ebs-copy-confirm, part 2c).

use oss_cluster::copies::CopyRule;

use super::write_limit::Bounded;

/// The writer's copy gate, when it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishAfterCopies {
    /// `enforce`: publish only with enough copies; `observe` (false): ask,
    /// count and publish anyway.
    pub enforce: bool,
    /// `OSS_EBS_MIN_COPIES` (2) and `OSS_EBS_MIN_ZONES` (2, or the copies
    /// when fewer).
    pub rule: CopyRule,
    /// `OSS_EBS_COPY_DEADLINE_MILLIS` (10,000, at most 60,000): the longest
    /// one commit's confirmations may take, and so the longest a shard's
    /// publisher stays locked on its holders.
    pub deadline_millis: u64,
}

/// Reads the switch (`off` by default; `observe` or `enforce`) and, when
/// on, its rule and deadline.
pub(in crate::boot) fn read(
    or: &dyn Fn(&str, &str) -> String,
    bounded: Bounded<'_>,
) -> Result<Option<PublishAfterCopies>, String> {
    let enforce = match or("OSS_EBS_PUBLISH_AFTER_COPIES", "off").as_str() {
        "off" => return Ok(None),
        "observe" => false,
        "enforce" => true,
        other => {
            return Err(format!(
                "serverless.copies.publish_gate [{other}] must be off, observe or enforce"
            ));
        }
    };
    let copies = bounded("OSS_EBS_MIN_COPIES", "2", 1, 8)?;
    // Two zones by default, never more than the copies asked for.
    let zones = bounded("OSS_EBS_MIN_ZONES", "2", 1, 8)?.min(copies);
    let rule = CopyRule::new(
        usize::try_from(copies).unwrap_or(2),
        usize::try_from(zones).unwrap_or(2),
    )
    .map_err(|e| format!("OSS_EBS_MIN_COPIES and OSS_EBS_MIN_ZONES: {e}"))?;
    Ok(Some(PublishAfterCopies {
        enforce,
        rule,
        deadline_millis: bounded(
            "OSS_EBS_COPY_DEADLINE_MILLIS",
            &DEADLINE_MILLIS.to_string(),
            100,
            60_000,
        )?,
    }))
}

/// `OSS_EBS_COPY_DEADLINE_MILLIS`'s default.
pub(crate) const DEADLINE_MILLIS: u64 = 10_000;

impl super::NodeConfig {
    /// Whether the object store keeps every published commit, so it counts
    /// as one copy (in a zone of its own) wherever copies are counted:
    /// true in every mode built so far, the hybrid one; an EBS-only mode
    /// turns it off here and nowhere else.
    #[must_use]
    pub fn object_store_keeps_commits(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn read_with(vars: &[(&str, &str)]) -> Result<Option<PublishAfterCopies>, String> {
        let vars: BTreeMap<&str, &str> = vars.iter().copied().collect();
        let get = |key: &str, default: &str| vars.get(key).copied().unwrap_or(default).to_owned();
        let bounded = |key: &str, default: &str, low: u64, high: u64| {
            let value: u64 = get(key, default)
                .parse()
                .map_err(|e| format!("{key}: {e}"))?;
            if (low..=high).contains(&value) {
                Ok(value)
            } else {
                Err(format!("{key} out of range"))
            }
        };
        read(&get, &bounded)
    }

    // docs/specs/ebs-copy-confirm AC-34
    #[test]
    fn the_copy_gate_is_off_by_default_and_checks_its_rule() {
        assert_eq!(read_with(&[]), Ok(None));
        let observe = read_with(&[("OSS_EBS_PUBLISH_AFTER_COPIES", "observe")])
            .expect("reads")
            .expect("on");
        assert!(!observe.enforce);
        assert_eq!(
            (observe.rule.min_copies(), observe.rule.min_zones()),
            (2, 2)
        );
        assert_eq!(observe.deadline_millis, 10_000);
        let enforce = read_with(&[
            ("OSS_EBS_PUBLISH_AFTER_COPIES", "enforce"),
            ("OSS_EBS_MIN_COPIES", "3"),
            ("OSS_EBS_MIN_ZONES", "1"),
        ])
        .expect("reads")
        .expect("on");
        assert!(enforce.enforce);
        assert_eq!(
            (enforce.rule.min_copies(), enforce.rule.min_zones()),
            (3, 1)
        );
        assert!(read_with(&[("OSS_EBS_PUBLISH_AFTER_COPIES", "on")]).is_err());
        // docs/specs/ebs-settings AC-1: more zones than copies is capped
        // at the copies, as a running gate caps it, not refused.
        let capped = read_with(&[
            ("OSS_EBS_PUBLISH_AFTER_COPIES", "enforce"),
            ("OSS_EBS_MIN_COPIES", "1"),
            ("OSS_EBS_MIN_ZONES", "2"),
        ])
        .expect("reads")
        .expect("on");
        assert_eq!((capped.rule.min_copies(), capped.rule.min_zones()), (1, 1));
        let one = read_with(&[
            ("OSS_EBS_PUBLISH_AFTER_COPIES", "enforce"),
            ("OSS_EBS_MIN_COPIES", "1"),
        ])
        .expect("reads")
        .expect("on");
        assert_eq!((one.rule.min_copies(), one.rule.min_zones()), (1, 1));
        assert!(
            read_with(&[
                ("OSS_EBS_PUBLISH_AFTER_COPIES", "observe"),
                ("OSS_EBS_COPY_DEADLINE_MILLIS", "50"),
            ])
            .is_err()
        );
        assert!(
            read_with(&[
                ("OSS_EBS_PUBLISH_AFTER_COPIES", "observe"),
                ("OSS_EBS_COPY_DEADLINE_MILLIS", "60001"),
            ])
            .is_err()
        );
    }
}
