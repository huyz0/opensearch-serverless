//! The `OSS_LOCAL_COPY_*` variables: local copies of the shards a reader
//! opens, kept in a directory of this node's disk.
//!
//! Without a directory the node keeps no copies, as it always did.

use std::path::PathBuf;

use super::write_limit::Bounded;
use crate::local_copy::{ConfirmLane, Settings};
use crate::quorum_log_setting as q;

/// The most bytes the copies may be given: 1 PiB.
const MAX_BYTES: u64 = 1 << 50;

pub(in crate::boot) mod state_role;

/// Reads the copies through `or` (key, default) and `bounded`:
/// `OSS_LOCAL_COPY_DIR` (empty for none) needs `OSS_LOCAL_COPY_BYTES` of at
/// least 1 MiB and is refused beside `OSS_PAGE_CACHE_DIR`, which would keep
/// the same bytes on disk again.
pub(in crate::boot) fn read(
    or: &dyn Fn(&str, &str) -> String,
    bounded: Bounded<'_>,
) -> Result<Option<Settings>, String> {
    let dir = or("OSS_LOCAL_COPY_DIR", "");
    if dir.is_empty() {
        // The holder switch is the cluster's; a node keeping no copies
        // holds nothing, whatever it says (named in a start warning).
        return Ok(None);
    }
    // A drain cannot yet evacuate a bucket member's copies
    // (docs/specs/ebs-drain): a node with buckets holds for nobody.
    let confirm = if or("OSS_BUCKETS_ENABLED", "false") == "true" {
        None
    } else {
        confirm(or, bounded)?
    };
    if !or("OSS_PAGE_CACHE_DIR", "").is_empty() {
        return Err(
            "OSS_LOCAL_COPY_DIR and OSS_PAGE_CACHE_DIR cannot both be set: both keep the same bytes on disk"
                .to_owned(),
        );
    }
    let bytes = bounded("OSS_LOCAL_COPY_BYTES", "0", 0, MAX_BYTES)?;
    if bytes < 1 << 20 {
        return Err(format!(
            "OSS_LOCAL_COPY_DIR is set, so OSS_LOCAL_COPY_BYTES [{bytes}] must be at least 1 MiB"
        ));
    }
    let max_extents = bounded("OSS_LOCAL_COPY_MAX_EXTENTS", "100000", 1, 10_000_000)?;
    Ok(Some(Settings {
        dir: PathBuf::from(dir),
        bytes,
        max_extents: usize::try_from(max_extents).unwrap_or(usize::MAX),
        // `indices.recovery.max_bytes_per_sec` in the register sets it while
        // the node runs (crate::copy_tuning); this is its default.
        bytes_per_second: crate::copy_tuning::DEFAULT_RECOVERY,
        confirm_bulk: match confirm {
            Some(_) => Some(lane_of(
                bounded,
                crate::copies_setting::CONFIRM_BULK_WORKERS.setting(),
                crate::copies_setting::CONFIRM_BULK_QUEUE.setting(),
            )?),
            None => None,
        },
        confirm,
    }))
}

/// `serverless.copies.holder.enabled` (`false`, read at start through the
/// variable it replaced, `OSS_EBS_COPY_CONFIRM`): EBS mode's copy
/// confirmations, on a lane of `serverless.copies.confirm.workers` (4)
/// workers and a queue of `serverless.copies.confirm.queue` (64).
fn confirm(
    or: &dyn Fn(&str, &str) -> String,
    bounded: Bounded<'_>,
) -> Result<Option<ConfirmLane>, String> {
    match or("OSS_EBS_COPY_CONFIRM", "false").as_str() {
        "false" => Ok(None),
        "true" => Ok(Some(ConfirmLane {
            workers: usize::try_from(bounded("OSS_EBS_COPY_CONFIRM_WORKERS", "4", 1, 64)?)
                .unwrap_or(4),
            queue: usize::try_from(bounded("OSS_EBS_COPY_CONFIRM_QUEUE", "64", 1, 4_096)?)
                .unwrap_or(64),
        })),
        other => Err(format!(
            "serverless.copies.holder.enabled [{other}] must be true or false"
        )),
    }
}

/// The lane that serves other nodes' reads of the local copies, when the
/// node keeps any: `serverless.copies.peer_reads.workers` (2) workers and a
/// queue of `serverless.copies.peer_reads.queue` (32), read from the
/// register at start.
pub(in crate::boot) fn serving(
    or: &dyn Fn(&str, &str) -> String,
    bounded: Bounded<'_>,
) -> Result<Option<ConfirmLane>, String> {
    if or("OSS_LOCAL_COPY_DIR", "").is_empty() {
        return Ok(None);
    }
    lane_of(
        bounded,
        crate::copies_setting::PEER_READ_WORKERS.setting(),
        crate::copies_setting::PEER_READ_QUEUE.setting(),
    )
    .map(Some)
}

/// A lane of the `workers` and `queue` settings, read from the register at
/// start: the lookup answers them checked by their settings, or by their
/// defaults; the bounds are the settings' own.
fn lane_of(
    bounded: Bounded<'_>,
    workers: &oss_types::settings::Setting,
    queue: &oss_types::settings::Setting,
) -> Result<ConfirmLane, String> {
    let read = |setting: &oss_types::settings::Setting| -> Result<usize, String> {
        let oss_types::settings::Kind::Int { default, min, max } = setting.kind else {
            return Err(format!("[{}] is not a number setting", setting.key));
        };
        let low = u64::try_from(min).unwrap_or(1);
        let high = u64::try_from(max).unwrap_or(low);
        let value = bounded(setting.key, &default.to_string(), low, high)?;
        Ok(usize::try_from(value).unwrap_or(1))
    };
    Ok(ConfirmLane {
        workers: read(workers)?,
        queue: read(queue)?,
    })
}

/// `serverless.wal.node_log.quorum.replica.enabled` and its lane and size,
/// read from the register at start: `None` when off, or when the node has
/// no local copy directory to keep the journal in (named in a start
/// warning).
pub(in crate::boot) fn quorum(
    or: &dyn Fn(&str, &str) -> String,
    bounded: Bounded<'_>,
) -> Result<Option<q::QuorumConfig>, String> {
    let on = or(q::REPLICA_ENABLED.setting().key, "false");
    if on != "true" || or("OSS_LOCAL_COPY_DIR", "").is_empty() {
        return Ok(None);
    }
    let int = |setting: &oss_types::settings::Setting| -> Result<u64, String> {
        let (default, low, high) = match setting.kind {
            oss_types::settings::Kind::Int { default, min, max } => {
                (i64::from(default), i64::from(min), i64::from(max))
            }
            oss_types::settings::Kind::Long { default, min, max } => (default, min, max),
            _ => return Err(format!("[{}] is not a number setting", setting.key)),
        };
        let low = u64::try_from(low).unwrap_or(1);
        let high = u64::try_from(high).unwrap_or(low);
        bounded(setting.key, &default.to_string(), low, high)
    };
    Ok(Some(q::QuorumConfig {
        workers: usize::try_from(int(q::REPLICA_WORKERS.setting())?).unwrap_or(1),
        queue: usize::try_from(int(q::REPLICA_QUEUE.setting())?).unwrap_or(1),
        max_bytes: int(q::REPLICA_MAX_BYTES.setting())?,
        writes: or(q::ENABLED.setting().key, "false") == "true",
    }))
}

/// `quorum`, refused when `shards` (the shards' registers on the state
/// group, where every index is `ebs`) and this node writes no quorum write
/// log: each create there would otherwise be refused.
pub(in crate::boot) fn needed_by(
    shards: bool,
    quorum: Option<q::QuorumConfig>,
) -> Result<Option<q::QuorumConfig>, String> {
    if shards && !quorum.as_ref().is_some_and(|q| q.writes) {
        return Err(format!(
            "serverless.state.shards.backend [group] keeps every index on node disks, which \
             needs the quorum write log: give the node a local copy directory \
             (serverless.node.local_copy_dir) and leave {} and {} on (they default to true there)",
            q::REPLICA_ENABLED.setting().key,
            q::ENABLED.setting().key
        ));
    }
    Ok(quorum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn read_with(vars: &[(&str, &str)]) -> Result<Option<Settings>, String> {
        let vars: BTreeMap<&str, &str> = vars.iter().copied().collect();
        let get = |key: &str, default: &str| vars.get(key).copied().unwrap_or(default).to_owned();
        let bounded = |key: &str, default: &str, low: u64, high: u64| {
            let value: u64 = get(key, default)
                .parse()
                .map_err(|e| format!("{key}: {e}"))?;
            if (low..=high).contains(&value) {
                Ok(value)
            } else {
                Err(format!("{key} [{value}] is not within {low} to {high}"))
            }
        };
        read(&get, &bounded)
    }

    const ON: [(&str, &str); 2] = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];

    // docs/specs/local-copy-wiring AC-1, AC-2
    #[test]
    fn copies_are_off_without_a_directory_and_have_their_defaults_with_one() {
        assert_eq!(read_with(&[("OSS_LOCAL_COPY_BYTES", "5")]), Ok(None));
        assert_eq!(
            read_with(&ON),
            Ok(Some(Settings {
                dir: PathBuf::from("/data/copies"),
                bytes: 1 << 20,
                max_extents: 100_000,
                bytes_per_second: 128 << 20,
                confirm: None,
                confirm_bulk: None,
            }))
        );
        let mut set = ON.to_vec();
        set.extend([
            ("OSS_LOCAL_COPY_MAX_EXTENTS", "7"),
            ("OSS_LOCAL_COPY_BYTES_PER_SECOND", "1000"),
        ]);
        let got = read_with(&set).unwrap().unwrap();
        // docs/specs/ebs-settings AC-6: the rate is the register's
        // `indices.recovery.max_bytes_per_sec` now; the variable is ignored.
        assert_eq!((got.max_extents, got.bytes_per_second), (7, 128 << 20));
    }

    // docs/specs/local-copy-wiring AC-2
    #[test]
    fn a_directory_without_enough_bytes_or_beside_a_page_cache_tier_is_refused() {
        for (vars, names) in [
            (vec![ON[0]], "OSS_LOCAL_COPY_BYTES"),
            (
                vec![ON[0], ("OSS_LOCAL_COPY_BYTES", "1048575")],
                "OSS_LOCAL_COPY_BYTES",
            ),
            (
                vec![ON[0], ON[1], ("OSS_PAGE_CACHE_DIR", "/data/tier")],
                "OSS_PAGE_CACHE_DIR",
            ),
            (
                vec![ON[0], ON[1], ("OSS_LOCAL_COPY_MAX_EXTENTS", "0")],
                "OSS_LOCAL_COPY_MAX_EXTENTS",
            ),
        ] {
            let err = read_with(&vars).unwrap_err();
            assert!(err.contains(names), "{err}");
        }
    }

    // docs/specs/ebs-copy-confirm AC-23
    #[test]
    fn copy_confirmations_are_off_by_default_and_need_local_copies() {
        assert_eq!(read_with(&ON).unwrap().unwrap().confirm, None);
        let mut on = ON.to_vec();
        on.push(("OSS_EBS_COPY_CONFIRM", "true"));
        assert_eq!(
            read_with(&on).unwrap().unwrap().confirm,
            Some(ConfirmLane {
                workers: 4,
                queue: 64
            })
        );
        on.extend([
            ("OSS_EBS_COPY_CONFIRM_WORKERS", "2"),
            ("OSS_EBS_COPY_CONFIRM_QUEUE", "9"),
        ]);
        assert_eq!(
            read_with(&on).unwrap().unwrap().confirm,
            Some(ConfirmLane {
                workers: 2,
                queue: 9
            })
        );
        for (vars, names) in [
            (
                vec![ON[0], ON[1], ("OSS_EBS_COPY_CONFIRM", "yes")],
                "serverless.copies.holder.enabled",
            ),
            (
                vec![
                    ON[0],
                    ON[1],
                    ("OSS_EBS_COPY_CONFIRM", "true"),
                    ("OSS_EBS_COPY_CONFIRM_WORKERS", "0"),
                ],
                "OSS_EBS_COPY_CONFIRM_WORKERS",
            ),
            (
                vec![
                    ON[0],
                    ON[1],
                    ("OSS_EBS_COPY_CONFIRM", "true"),
                    ("OSS_EBS_COPY_CONFIRM_QUEUE", "5000"),
                ],
                "OSS_EBS_COPY_CONFIRM_QUEUE",
            ),
        ] {
            let err = read_with(&vars).unwrap_err();
            assert!(err.contains(names), "{err}");
        }
    }

    // docs/specs/ebs-drain AC-2, docs/specs/ebs-settings AC-4
    #[test]
    fn copy_confirmations_are_off_with_buckets_or_without_copies() {
        let mut on = ON.to_vec();
        on.push(("OSS_EBS_COPY_CONFIRM", "true"));
        on.push(("OSS_BUCKETS_ENABLED", "true"));
        let held = read_with(&on).unwrap().unwrap();
        assert_eq!(held.confirm, None, "buckets: the node holds for nobody");
        assert_eq!(
            read_with(&[("OSS_EBS_COPY_CONFIRM", "true")]),
            Ok(None),
            "no directory: no copies, nothing held, and the node starts"
        );
        on.pop();
        on.push(("OSS_BUCKETS_ENABLED", "false"));
        assert!(read_with(&on).unwrap().unwrap().confirm.is_some());
        let mut off = ON.to_vec();
        off.push(("OSS_BUCKETS_ENABLED", "true"));
        assert_eq!(read_with(&off).unwrap().unwrap().confirm, None);
    }

    // docs/specs/metadata-on-state AC-39
    #[test]
    fn shards_on_the_group_need_the_quorum_write_log() {
        let quorum = |writes| q::QuorumConfig {
            workers: 1,
            queue: 1,
            max_bytes: 1,
            writes,
        };
        let refused = needed_by(true, None).unwrap_err();
        assert!(refused.contains(q::ENABLED.setting().key), "{refused}");
        assert!(
            needed_by(true, Some(quorum(false))).is_err(),
            "a replica that writes nothing"
        );
        assert_eq!(needed_by(true, Some(quorum(true))), Ok(Some(quorum(true))));
        assert_eq!(needed_by(false, None), Ok(None), "blob shards need none");
    }
}
