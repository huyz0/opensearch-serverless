//! The `OSS_LOCAL_COPY_*` variables: local copies of the shards a reader
//! opens, kept in a directory of this node's disk.
//!
//! Without a directory the node keeps no copies, as it always did.

use std::path::PathBuf;

use super::write_limit::Bounded;
use crate::local_copy::{ConfirmLane, Settings};

/// The most bytes the copies may be given: 1 PiB.
const MAX_BYTES: u64 = 1 << 50;

/// Reads the copies through `or` (key, default) and `bounded`:
/// `OSS_LOCAL_COPY_DIR` (empty for none) needs `OSS_LOCAL_COPY_BYTES` of at
/// least 1 MiB and is refused beside `OSS_PAGE_CACHE_DIR`, which would keep
/// the same bytes on disk again.
pub(in crate::boot) fn read(
    or: &dyn Fn(&str, &str) -> String,
    bounded: Bounded<'_>,
) -> Result<Option<Settings>, String> {
    let dir = or("OSS_LOCAL_COPY_DIR", "");
    let confirm = confirm(or, bounded)?;
    // A drain cannot yet evacuate a bucket member's copies (docs/specs/ebs-drain).
    if confirm.is_some() && or("OSS_BUCKETS_ENABLED", "false") == "true" {
        return Err(
            "OSS_EBS_COPY_CONFIRM cannot be on with OSS_BUCKETS_ENABLED: a drain cannot evacuate bucket members yet"
                .to_owned(),
        );
    }
    if dir.is_empty() {
        return match confirm {
            Some(_) => Err(
                "OSS_EBS_COPY_CONFIRM needs OSS_LOCAL_COPY_DIR: the copies it confirms live there"
                    .to_owned(),
            ),
            None => Ok(None),
        };
    }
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
        bytes_per_second: bounded("OSS_LOCAL_COPY_BYTES_PER_SECOND", "134217728", 1, MAX_BYTES)?,
        confirm,
    }))
}

/// `OSS_EBS_COPY_CONFIRM` (`false`): EBS mode's copy confirmations, on a
/// lane of `OSS_EBS_COPY_CONFIRM_WORKERS` (4) workers and a queue of
/// `OSS_EBS_COPY_CONFIRM_QUEUE` (64).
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
            "OSS_EBS_COPY_CONFIRM [{other}] must be true or false"
        )),
    }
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
            }))
        );
        let mut set = ON.to_vec();
        set.extend([
            ("OSS_LOCAL_COPY_MAX_EXTENTS", "7"),
            ("OSS_LOCAL_COPY_BYTES_PER_SECOND", "1000"),
        ]);
        let got = read_with(&set).unwrap().unwrap();
        assert_eq!((got.max_extents, got.bytes_per_second), (7, 1000));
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
            (
                vec![ON[0], ON[1], ("OSS_LOCAL_COPY_BYTES_PER_SECOND", "0")],
                "OSS_LOCAL_COPY_BYTES_PER_SECOND",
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
            (vec![("OSS_EBS_COPY_CONFIRM", "true")], "OSS_LOCAL_COPY_DIR"),
            (
                vec![ON[0], ON[1], ("OSS_EBS_COPY_CONFIRM", "yes")],
                "OSS_EBS_COPY_CONFIRM",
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

    // docs/specs/ebs-drain AC-2
    #[test]
    fn copy_confirmations_are_refused_with_buckets() {
        let mut on = ON.to_vec();
        on.push(("OSS_EBS_COPY_CONFIRM", "true"));
        on.push(("OSS_BUCKETS_ENABLED", "true"));
        let err = read_with(&on).unwrap_err();
        assert!(err.contains("OSS_BUCKETS_ENABLED"), "{err}");
        on.pop();
        on.push(("OSS_BUCKETS_ENABLED", "false"));
        assert!(read_with(&on).unwrap().unwrap().confirm.is_some());
        let mut off = ON.to_vec();
        off.push(("OSS_BUCKETS_ENABLED", "true"));
        assert_eq!(read_with(&off).unwrap().unwrap().confirm, None);
    }
}
