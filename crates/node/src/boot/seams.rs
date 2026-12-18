//! The seams this node has and which provider each runs (ADR 0197).
//!
//! One line a seam is written when the node starts, so a rollout where nodes
//! differ (a provider setting changes at a restart) can be read from the logs.

use std::sync::Arc;

use oss_blob::{BlobStore, Credentials, FsStore, S3Config, S3Store};
use oss_types::provider::{Row, Scope, Seam};

use super::provider::MEMBERSHIP;
use super::{NodeConfig, StoreChoice};

/// The blob store seam (ADR 0197). Its name is read from the bootstrap
/// environment (`OSS_STORE`) because the cluster register is stored in the
/// store itself, so it cannot be a cluster setting.
pub(crate) const BLOB_STORE: Seam<StoreChoice, dyn BlobStore> = Seam::new(
    "blob_store",
    "OSS_STORE",
    Scope::Bootstrap,
    "fs",
    &[("fs", fs_store), ("s3", s3_store)],
);

fn fs_store(choice: &StoreChoice) -> Result<Arc<dyn BlobStore>, String> {
    let StoreChoice::Fs { root } = choice else {
        return Err("the configuration names another store".to_owned());
    };
    FsStore::new(root)
        .map(|s| Arc::new(s) as Arc<dyn BlobStore>)
        .map_err(|e| e.to_string())
}

fn s3_store(choice: &StoreChoice) -> Result<Arc<dyn BlobStore>, String> {
    let StoreChoice::S3 {
        endpoint,
        bucket,
        region,
        access_key,
        secret_key,
    } = choice
    else {
        return Err("the configuration names another store".to_owned());
    };
    S3Store::new(S3Config::new(
        endpoint,
        bucket,
        region,
        Credentials::new(access_key, secret_key),
    ))
    .map(|s| Arc::new(s) as Arc<dyn BlobStore>)
    .map_err(|e| e.to_string())
}

/// Every seam the node declares, in a fixed order.
pub fn table() -> Vec<Row> {
    // ALLOC: two rows, at start.
    vec![MEMBERSHIP.row(), BLOB_STORE.row()]
}

/// One line for each seam: its id, the provider this node runs, the key that
/// names it, when the key is read and the names this build has.
pub fn lines(config: &NodeConfig) -> Vec<String> {
    table()
        .into_iter()
        .map(|row| {
            let running = match row.id {
                "membership" => config.membership.provider.as_str(),
                "blob_store" => config.store.name(),
                _ => "unknown",
            };
            format!(
                "seam {} runs {running} ({} {}; this build has {})",
                row.id,
                row.setting_key,
                row.scope.label(),
                row.valid.join(", ")
            )
        })
        .collect() // ALLOC: one line a seam, at start.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_seam_has_a_unique_id_and_a_default_it_provides() {
        let rows = table();
        let mut ids: Vec<_> = rows.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), rows.len());
        for row in rows {
            assert!(
                row.valid.contains(&row.default),
                "{}: default is not a provider",
                row.id
            );
        }
    }

    #[test]
    fn the_blob_store_is_a_bootstrap_seam_and_membership_a_cluster_one() {
        let rows = table();
        let scope = |id| rows.iter().find(|r| r.id == id).map(|r| r.scope);
        assert_eq!(
            scope("blob_store"),
            Some(oss_types::provider::Scope::Bootstrap)
        );
        assert_eq!(
            scope("membership"),
            Some(oss_types::provider::Scope::ClusterAtStart)
        );
        let membership = rows.iter().find(|r| r.id == "membership").unwrap();
        assert_eq!(membership.valid, vec!["s3-lease", "seeds", "kubernetes"]);
        let store = rows.iter().find(|r| r.id == "blob_store").unwrap();
        assert_eq!(store.valid, vec!["fs", "s3"]);
        assert_eq!(store.setting_key, "OSS_STORE");
    }

    fn node(extra: &[(&str, &str)]) -> NodeConfig {
        let mut pairs = vec![
            ("OSS_NODE_ID", "n1"),
            ("OSS_STORE", "fs"),
            ("OSS_FS_ROOT", "/data"),
        ];
        pairs.extend_from_slice(extra);
        NodeConfig::from_lookup(|key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        })
        .expect("valid")
    }

    #[test]
    fn a_line_says_which_provider_each_seam_runs() {
        let lines = lines(&node(&[]));
        assert_eq!(
            lines,
            vec![
                "seam membership runs s3-lease (serverless.membership.provider cluster-at-start; this build has s3-lease, seeds, kubernetes)",
                "seam blob_store runs fs (OSS_STORE bootstrap; this build has fs, s3)",
            ]
        );
    }

    #[test]
    fn a_store_the_configuration_names_builds_and_another_is_refused() {
        let dir = std::env::temp_dir().join(format!("oss-seam-{}", std::process::id()));
        let fs = StoreChoice::Fs { root: dir.clone() };
        assert!(BLOB_STORE.build("fs", &fs).is_ok());
        let err = BLOB_STORE.build("s3", &fs).err().expect("refused");
        assert!(err.to_string().contains("another store"), "{err}");
        let err = BLOB_STORE.build("gcs", &fs).err().expect("unknown");
        assert_eq!(
            err.to_string(),
            "blob_store provider [gcs] is not one of fs, s3"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
