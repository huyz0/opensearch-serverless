use super::tests::{env, held};
use super::{over, warnings};
use crate::boot::config::NodeConfig;

#[test]
fn the_snapshot_knobs_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [
        ("OSS_SNAPSHOTS_ENABLED", "true"),
        ("OSS_STOCK_REPO_ROOTS", "/env"),
        ("OSS_STOCK_RESTORE_FANOUT", "3"),
    ];
    let held = held(&[
        ("serverless.snapshots.enabled", "false"),
        ("serverless.snapshots.take.enabled", "false"),
        ("serverless.snapshots.restore.enabled", "false"),
        ("serverless.snapshots.take.capture_aliases", "true"),
        ("serverless.snapshots.take.partial_shards", "true"),
        ("serverless.snapshots.take.capture_global_state", "true"),
        ("serverless.snapshots.stock.enabled", "true"),
        ("serverless.snapshots.stock.fs_roots", "/srv/a,/srv/b"),
        ("serverless.snapshots.stock.s3_roots", "bkt/p"),
        ("serverless.snapshots.stock.restore_fanout", "16"),
        ("serverless.snapshots.stock.export.enabled", "true"),
        ("serverless.snapshots.stock.export.fs_roots", "/out"),
        ("serverless.snapshots.stock.export.s3_roots", "bkt/out"),
        ("serverless.snapshots.restore.background.enabled", "true"),
        ("serverless.snapshots.restore.background.max", "4"),
        ("serverless.snapshots.restore.background.grace_millis", "9"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held))
        .expect("valid")
        .snapshots;
    assert!(!c.enabled && !c.take && !c.restore);
    assert!(c.take_capture_aliases && c.take_partial_shards && c.take_capture_global_state);
    assert!(c.stock && c.stock_export && c.restore_background);
    assert_eq!(c.stock_fs_roots, "/srv/a,/srv/b");
    assert_eq!(c.stock_s3_roots, "bkt/p");
    assert_eq!(c.stock_export_fs_roots, "/out");
    assert_eq!(c.stock_export_s3_roots, "bkt/out");
    assert_eq!(c.stock_fanout, 16);
    assert_eq!(c.restore_background_max, 4);
    assert_eq!(c.restore_background_grace_millis, 9);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none()))
        .expect("valid")
        .snapshots;
    assert!(none.enabled && none.take && none.restore, "defaults on");
    assert!(!none.take_capture_aliases && !none.take_partial_shards);
    assert!(!none.take_capture_global_state && !none.restore_background);
    assert!(!none.stock && !none.stock_export);
    assert_eq!(none.stock_fs_roots, "", "not the environment's /env");
    assert_eq!(none.stock_s3_roots, "");
    assert_eq!(none.stock_export_fs_roots, "");
    assert_eq!(none.stock_export_s3_roots, "");
    assert_eq!(none.stock_fanout, 8, "not the environment's 3");
    assert_eq!(none.restore_background_max, 2);
    assert_eq!(none.restore_background_grace_millis, 30_000);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 3, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.snapshots.stock.fs_roots"))
    );
}

#[test]
fn a_snapshot_value_out_of_its_range_falls_back_to_its_default_and_is_named() {
    for (key, field) in [
        ("serverless.snapshots.stock.restore_fanout", "fanout"),
        ("serverless.snapshots.restore.background.max", "max"),
        (
            "serverless.snapshots.restore.background.grace_millis",
            "grace",
        ),
    ] {
        let bad = held(&[(key, "100000000")]);
        let c = NodeConfig::from_lookup(over(env(&[]), &bad))
            .expect("valid")
            .snapshots;
        assert_eq!(
            (
                c.stock_fanout,
                c.restore_background_max,
                c.restore_background_grace_millis
            ),
            (8, 2, 30_000),
            "{field}"
        );
        assert!(warnings(&env(&[]), &bad).iter().any(|w| w.contains(key)));
    }
}

fn held_none() -> impl oss_types::settings::Source {
    held(&[])
}

#[test]
fn the_stock_roots_are_written_by_the_security_administrator_only() {
    use crate::settings::snapshots::{
        ROOT_KEYS, STOCK_EXPORT_FS_ROOTS, STOCK_EXPORT_S3_ROOTS, STOCK_FS_ROOTS, STOCK_S3_ROOTS,
    };
    let keys = [
        STOCK_FS_ROOTS.setting().key,
        STOCK_S3_ROOTS.setting().key,
        STOCK_EXPORT_FS_ROOTS.setting().key,
        STOCK_EXPORT_S3_ROOTS.setting().key,
    ];
    assert_eq!(keys, ROOT_KEYS);
    for key in keys {
        assert!(
            crate::security_runtime::admin_only_setting(key),
            "{key} is open to any cluster settings writer"
        );
    }
    // The switches stay open to any writer: only the roots bound what is read or written.
    assert!(!crate::security_runtime::admin_only_setting(
        "serverless.snapshots.stock.enabled"
    ));
}

#[test]
fn the_index_confirm_window_comes_from_the_register_and_its_variable_is_ignored_and_named() {
    let pairs = [("OSS_INDEX_CONFIRM_MS", "9")];
    let set = held(&[("serverless.index_cache.confirm_millis", "250")]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &set)).expect("valid");
    assert_eq!(c.index_confirm_millis, 250);
    let off = held(&[("serverless.index_cache.confirm_millis", "0")]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &off)).expect("valid");
    assert_eq!(c.index_confirm_millis, 0, "0 turns the cache off");
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.index_confirm_millis, 5_000, "not the environment's 9");
    let warned = warnings(&env(&pairs), &set);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("serverless.index_cache.confirm_millis"));
}

#[test]
fn the_index_confirm_window_is_bounded_to_a_day() {
    let top = held(&[("serverless.index_cache.confirm_millis", "86400000")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &top)).expect("valid");
    assert_eq!(c.index_confirm_millis, 86_400_000);
    let past = held(&[("serverless.index_cache.confirm_millis", "86400001")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &past)).expect("valid");
    assert_eq!(
        c.index_confirm_millis, 5_000,
        "past the bound the default holds"
    );
    assert!(
        warnings(&env(&[]), &past)
            .iter()
            .any(|w| w.contains("serverless.index_cache.confirm_millis"))
    );
}
