//! `serverless.state.backup.*`: where a node backs up the state role's
//! groups and from which set it restores ([ADR 0910]). Node settings, read
//! at start: a restore reads them on a node that has no state yet, before
//! any cluster setting exists.
//!
//! [ADR 0910]: ../../../../../docs/adr/0910-the-state-role-backs-up-its-groups-to-an-object-store.md

use std::time::Duration;

use oss_types::settings::{BoolSetting, LongSetting, Scope, SettingError, Source, StrSetting};

/// `serverless.state.backup.enabled`: back up the groups.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.state.backup.enabled",
    false,
    Scope::Node,
    "Back up the state role's groups to `serverless.state.backup.store`: the node leading the \
     root group uploads each group's snapshot and a set naming them. Needs a store.",
);
/// `serverless.state.backup.interval_millis`: time between backup rounds.
pub const INTERVAL_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.backup.interval_millis",
    900_000,
    10_000,
    86_400_000,
    Scope::Node,
    "Milliseconds between backup rounds. A round snapshots every group that changed, and a \
     snapshot holds that group's writes while it is written, so keep it long; a round with no \
     change makes no request.",
);
/// `serverless.state.backup.keep`: sets kept.
pub const KEEP: LongSetting = LongSetting::new(
    "serverless.state.backup.keep",
    24,
    1,
    10_000,
    Scope::Node,
    "Backup sets kept; an older set and every snapshot only it names are deleted.",
);
/// `serverless.state.backup.store`: `fs` or `s3`.
pub const STORE: StrSetting = StrSetting::new(
    "serverless.state.backup.store",
    "",
    Scope::Node,
    "Where backups go and restores come from: `fs` (a directory) or `s3` (a bucket, in any \
     region; credentials are the node's own S3 ones, or OSS_STATE_BACKUP_S3_ACCESS_KEY and \
     OSS_STATE_BACKUP_S3_SECRET_KEY in the environment). Empty for none.",
);
/// `serverless.state.backup.fs.location`: the directory of an `fs` store.
pub const FS_LOCATION: StrSetting = StrSetting::new(
    "serverless.state.backup.fs.location",
    "",
    Scope::Node,
    "The directory backups go to when the store is `fs`.",
);
/// `serverless.state.backup.s3.endpoint`.
pub const S3_ENDPOINT: StrSetting = StrSetting::new(
    "serverless.state.backup.s3.endpoint",
    "",
    Scope::Node,
    "The S3 endpoint backups go to when the store is `s3`.",
);
/// `serverless.state.backup.s3.bucket`.
pub const S3_BUCKET: StrSetting = StrSetting::new(
    "serverless.state.backup.s3.bucket",
    "",
    Scope::Node,
    "The bucket backups go to when the store is `s3`.",
);
/// `serverless.state.backup.s3.region`.
pub const S3_REGION: StrSetting = StrSetting::new(
    "serverless.state.backup.s3.region",
    "us-east-1",
    Scope::Node,
    "The region of the backup bucket.",
);
/// `serverless.state.backup.s3.base_path`: the prefix inside the bucket.
pub const S3_BASE_PATH: StrSetting = StrSetting::new(
    "serverless.state.backup.s3.base_path",
    "state-backup",
    Scope::Node,
    "The key prefix backups are written under in the bucket.",
);
/// `serverless.state.backup.restore_set`: the set to restore at a first boot.
pub const RESTORE_SET: LongSetting = LongSetting::new(
    "serverless.state.backup.restore_set",
    0,
    0,
    i64::MAX,
    Scope::Node,
    "Restore the state role from this backup set (its number in the store's `latest`) at this \
     voter's first boot; 0 for none. Set the same set on every voter of the new cluster. A \
     node that has booted before ignores it.",
);

/// Where backups go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A directory.
    Fs(String),
    /// A bucket.
    S3 {
        /// The endpoint.
        endpoint: String,
        /// The bucket.
        bucket: String,
        /// The region.
        region: String,
        /// The key prefix, without a trailing slash.
        base_path: String,
    },
}

/// The backup settings.
#[derive(Clone, Debug)]
pub struct BackupConfig {
    /// Back up at all.
    pub enabled: bool,
    /// Time between rounds.
    pub interval: Duration,
    /// Sets kept.
    pub keep: usize,
    /// Where, when set.
    pub target: Option<Target>,
    /// The set to restore at a first boot.
    pub restore_set: Option<u64>,
    /// Credentials for an `s3` store, from the environment
    /// (`OSS_STATE_BACKUP_S3_ACCESS_KEY`, `OSS_STATE_BACKUP_S3_SECRET_KEY`);
    /// `None` for the node's own.
    pub credentials: Option<oss_blob::Credentials>,
}

/// The backup settings in `source`.
///
/// # Errors
/// A value out of bounds, a store that is not `fs` or `s3` or lacks its
/// location, or backups or a restore asked for with no store.
pub(super) fn read(source: &dyn Source) -> Result<BackupConfig, SettingError> {
    let bad = |key: &str, message: &str| SettingError {
        key: key.to_owned(),
        message: message.to_owned(),
    };
    let target = match STORE.get(source) {
        "" => None,
        "fs" => {
            let location = FS_LOCATION.get(source);
            if location.is_empty() {
                return Err(bad(FS_LOCATION.key(), "is needed with store fs"));
            }
            Some(Target::Fs(location.to_owned()))
        }
        "s3" => {
            let (endpoint, bucket) = (S3_ENDPOINT.get(source), S3_BUCKET.get(source));
            if endpoint.is_empty() || bucket.is_empty() {
                return Err(bad(
                    S3_BUCKET.key(),
                    "store s3 needs serverless.state.backup.s3.endpoint and .bucket",
                ));
            }
            Some(Target::S3 {
                endpoint: endpoint.to_owned(),
                bucket: bucket.to_owned(),
                region: S3_REGION.get(source).to_owned(),
                base_path: S3_BASE_PATH.get(source).trim_matches('/').to_owned(),
            })
        }
        _ => return Err(bad(STORE.key(), "is not fs or s3")),
    };
    let enabled = ENABLED.get(source)?;
    let restore = u64::try_from(RESTORE_SET.get(source)?).unwrap_or(0);
    if (enabled || restore != 0) && target.is_none() {
        return Err(bad(STORE.key(), "is needed to back up or restore"));
    }
    Ok(BackupConfig {
        enabled,
        interval: Duration::from_millis(u64::try_from(INTERVAL_MILLIS.get(source)?).unwrap_or(0)),
        keep: usize::try_from(KEEP.get(source)?).unwrap_or(1),
        target,
        restore_set: (restore != 0).then_some(restore),
        credentials: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_types::settings::Empty;

    fn of(pairs: &[(&str, &str)]) -> Result<BackupConfig, SettingError> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        read(&map)
    }

    #[test]
    fn off_by_default_with_no_store_and_a_long_interval() {
        let c = read(&Empty).unwrap();
        assert!(!c.enabled);
        assert_eq!(c.target, None);
        assert_eq!(c.restore_set, None);
        assert_eq!(c.interval, Duration::from_secs(900));
        assert_eq!(c.keep, 24);
    }

    #[test]
    fn a_store_needs_its_location_and_backups_or_a_restore_need_a_store() {
        assert!(of(&[("serverless.state.backup.store", "fs")]).is_err());
        assert!(of(&[("serverless.state.backup.store", "s3")]).is_err());
        assert!(of(&[("serverless.state.backup.store", "gcs")]).is_err());
        assert!(of(&[("serverless.state.backup.enabled", "true")]).is_err());
        assert!(of(&[("serverless.state.backup.restore_set", "4")]).is_err());
        assert!(of(&[("serverless.state.backup.interval_millis", "5")]).is_err());
        let s3 = of(&[
            ("serverless.state.backup.store", "s3"),
            (
                "serverless.state.backup.s3.endpoint",
                "http://localhost:9000",
            ),
            ("serverless.state.backup.s3.bucket", "b"),
            ("serverless.state.backup.s3.base_path", "/a/b/"),
            ("serverless.state.backup.restore_set", "7"),
        ])
        .unwrap();
        assert_eq!(s3.restore_set, Some(7));
        assert_eq!(
            s3.target,
            Some(Target::S3 {
                endpoint: "http://localhost:9000".into(),
                bucket: "b".into(),
                region: "us-east-1".into(),
                base_path: "a/b".into(),
            })
        );
        let fs = of(&[
            ("serverless.state.backup.store", "fs"),
            ("serverless.state.backup.fs.location", "/backups"),
            ("serverless.state.backup.enabled", "true"),
        ])
        .unwrap();
        assert!(fs.enabled);
        assert_eq!(fs.target, Some(Target::Fs("/backups".into())));
    }
}
