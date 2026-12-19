//! The transport replay capacity and the orphan register walk's budget,
//! read from the register at start.

use std::sync::Arc;

use oss_blob::{BlobStore, FsStore};
use oss_meta::ClusterConfig;

use super::node_config;
use super::tests::env;

#[test]
fn a_replay_capacity_out_of_bounds_takes_the_default_and_is_named() {
    let dir = std::env::temp_dir().join(format!("oss-persisted-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&dir).expect("store"));
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    ClusterConfig::new(store, "")
        .expect("config")
        .update(
            &[("serverless.transport.replay_capacity", Some("10"))],
            &mut buf,
        )
        .expect("update");
    let path = dir.to_string_lossy().into_owned();
    let (c, warned) = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect("config");
    assert_eq!(c.replay_capacity, 262_144);
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.transport.replay_capacity")),
        "{warned:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_replay_capacity_in_the_register_is_read_and_its_absence_is_the_default() {
    let dir = std::env::temp_dir().join(format!("oss-persisted-replay-set-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.to_string_lossy().into_owned();
    let (c, _) = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect("config");
    assert_eq!(c.replay_capacity, 262_144);
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&dir).expect("store"));
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    ClusterConfig::new(store, "")
        .expect("config")
        .update(
            &[("serverless.transport.replay_capacity", Some("500000"))],
            &mut buf,
        )
        .expect("update");
    let (c, warned) = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect("config");
    assert_eq!(c.replay_capacity, 500_000);
    assert!(warned.is_empty(), "{warned:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_orphan_register_budget_is_read_from_the_register_and_off_by_default() {
    let dir = std::env::temp_dir().join(format!("oss-persisted-orphans-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.to_string_lossy().into_owned();
    let (c, _) = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect("config");
    assert_eq!(c.orphan_register_slice_budget, 0, "off by default");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&dir).expect("store"));
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    ClusterConfig::new(store, "")
        .expect("config")
        .update(
            &[(
                "serverless.janitor.orphan_register_slice_budget",
                Some("200"),
            )],
            &mut buf,
        )
        .expect("update");
    let (c, _) = node_config(env(&[("OSS_FS_ROOT", path.as_str())])).expect("config");
    assert_eq!(c.orphan_register_slice_budget, 200);
    let _ = std::fs::remove_dir_all(&dir);
}
