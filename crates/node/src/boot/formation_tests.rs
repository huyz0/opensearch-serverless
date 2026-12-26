use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_meta::ClusterConfig;

use super::{Homes, bucket_catalog, bucket_members, bucket_shards, settle};
use crate::settings::formed::{FORMED, MEMBERS_FORMED, SHARDS_FORMED, reserved};

fn register(blob: &Arc<Emulator>) -> ClusterConfig {
    ClusterConfig::new(Arc::clone(blob) as Arc<dyn BlobStore>, "").unwrap()
}

fn start(blob: &Arc<Emulator>, group: bool) -> Result<(), String> {
    start_with(blob, (group, false, false))
}

/// A start with the catalog, the leases and the shards' registers on the
/// group or not.
fn start_with(blob: &Arc<Emulator>, homes: (bool, bool, bool)) -> Result<(), String> {
    let r = register(blob);
    let mut buf = vec![0u8; 1 << 16];
    let read = r.read(&mut buf).unwrap();
    settled(blob, &r, read, homes, &mut buf)
}

/// A start of a stock cluster's member: the catalog, leases and shards'
/// registers in the bucket.
fn start_stock(blob: &Arc<Emulator>) -> Result<(), String> {
    let r = register(blob);
    let mut buf = vec![0u8; 1 << 16];
    let read = r.read(&mut buf).unwrap();
    let no = || Ok(false);
    let homes = Homes {
        catalog_on_group: false,
        members_on_group: false,
        bucket_catalog: &no,
        bucket_members: &no,
        shards_on_group: false,
        bucket_shards: &no,
        stock: true,
    };
    settle(&r, read, &homes, &mut buf)
}

/// `settle` for `blob`, the bucket asked through the real probes.
fn settled(
    blob: &Arc<Emulator>,
    r: &ClusterConfig,
    read: oss_meta::ConfigValue,
    (catalog, members, shards): (bool, bool, bool),
    buf: &mut [u8],
) -> Result<(), String> {
    let has_catalog = || bucket_catalog(blob.as_ref(), "");
    let has_members = || bucket_members(blob.as_ref(), "");
    let has_shards = || bucket_shards(blob.as_ref(), "");
    let homes = Homes {
        catalog_on_group: catalog,
        members_on_group: members,
        bucket_catalog: &has_catalog,
        bucket_members: &has_members,
        shards_on_group: shards,
        bucket_shards: &has_shards,
        stock: false,
    };
    settle(r, read, &homes, buf)
}

#[test]
fn the_first_node_records_its_backend_and_a_node_set_otherwise_is_refused() {
    for (first, other) in [(false, true), (true, false)] {
        let blob = Arc::new(Emulator::new(1 << 20, 3));
        start(&blob, first).expect("the first start records");
        start(&blob, first).expect("the same backend starts");
        let refused = start(&blob, other).unwrap_err();
        assert!(
            refused.contains("serverless.state.metadata.backend"),
            "{refused}"
        );
        let held = register(&blob).read(&mut vec![0u8; 1 << 16]).unwrap();
        let named = if first { "group" } else { "blob" };
        assert_eq!(
            held.settings.get(FORMED),
            Some(&oss_format::Setting::Value(named.to_owned())),
            "the record is kept"
        );
    }
}

#[test]
fn a_recorded_backend_costs_no_request_after_the_start_read() {
    for group in [false, true] {
        let blob = Arc::new(Emulator::new(1 << 20, 3));
        start(&blob, group).unwrap();
        let r = register(&blob);
        let mut buf = vec![0u8; 1 << 16];
        let read = r.read(&mut buf).unwrap();
        let before = blob.meter().total();
        settled(&blob, &r, read, (group, false, false), &mut buf).unwrap();
        assert_eq!(blob.meter().total(), before);
        assert_eq!(
            blob.meter().count(S3Op::Put),
            1,
            "one write in the cluster's life"
        );
        let lists = blob.meter().count(S3Op::List);
        assert_eq!(lists, u64::from(group), "one look at the bucket's catalog");
    }
}

#[test]
fn an_unrecorded_cluster_with_its_catalog_in_the_bucket_stays_on_blob() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    let key = oss_format::descriptor_key("", "logs").unwrap();
    blob.create_register(&key, b"{}").unwrap();
    let refused = start(&blob, true).unwrap_err();
    assert!(refused.contains("[blob]"), "{refused}");
    let held = register(&blob).read(&mut vec![0u8; 1 << 16]).unwrap();
    assert_eq!(held.settings.get(FORMED), None, "nothing recorded");
    start(&blob, false).expect("a blob node starts and records");
    // Recorded as blob, a group node is refused by the record itself.
    assert!(start(&blob, true).unwrap_err().contains("[blob]"));
}

#[test]
fn only_the_record_is_reserved() {
    assert!(reserved(FORMED));
    assert!(reserved(MEMBERS_FORMED));
    assert!(reserved(SHARDS_FORMED));
    assert!(!reserved("serverless.state.metadata.backend"));
}

#[test]
fn the_leases_backend_is_recorded_in_the_same_write_and_a_node_set_otherwise_is_refused() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    start_with(&blob, (true, true, false)).expect("the first start records both");
    assert_eq!(
        blob.meter().count(S3Op::Put),
        1,
        "one write for both records"
    );
    start_with(&blob, (true, true, false)).expect("the same backends start");
    let refused = start_with(&blob, (true, false, false)).unwrap_err();
    assert!(
        refused.contains("serverless.state.membership.backend"),
        "{refused}"
    );
    let held = register(&blob).read(&mut vec![0u8; 1 << 16]).unwrap();
    assert_eq!(
        held.settings.get(MEMBERS_FORMED),
        Some(&oss_format::Setting::Value("group".to_owned()))
    );
}

#[test]
fn an_unrecorded_cluster_with_its_leases_in_the_bucket_keeps_them_there() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    let key = oss_format::members_index_key("").unwrap();
    blob.create_register(&key, b"n1").unwrap();
    let refused = start_with(&blob, (true, true, false)).unwrap_err();
    assert!(
        refused.contains("node leases in the object store"),
        "{refused}"
    );
    start_with(&blob, (true, false, false)).expect("leases on blob start");
}

#[test]
fn the_shards_backend_is_recorded_in_the_same_write_and_a_node_set_otherwise_is_refused() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    start_with(&blob, (true, true, true)).expect("the first start records all three");
    assert_eq!(
        blob.meter().count(S3Op::Put),
        1,
        "one write for every record"
    );
    start_with(&blob, (true, true, true)).expect("the same backends start");
    let refused = start_with(&blob, (true, true, false)).unwrap_err();
    assert!(
        refused.contains("serverless.state.shards.backend"),
        "{refused}"
    );
    let held = register(&blob).read(&mut vec![0u8; 1 << 16]).unwrap();
    assert_eq!(
        held.settings.get(SHARDS_FORMED),
        Some(&oss_format::Setting::Value("group".to_owned()))
    );
    // A cluster recorded on blob refuses a node for the group.
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    start_with(&blob, (true, true, false)).expect("records blob");
    let refused = start_with(&blob, (true, true, true)).unwrap_err();
    assert!(refused.contains("on [blob]"), "{refused}");
}

#[test]
fn an_unrecorded_cluster_with_heads_in_the_bucket_keeps_its_shards_there() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    blob.create_register(&oss_cluster::heads::shard_head_key("", "logs", 0), b"h")
        .unwrap();
    let refused = start_with(&blob, (true, true, true)).unwrap_err();
    assert!(refused.contains("commits in the object store"), "{refused}");
    start_with(&blob, (true, true, false)).expect("shards on blob start");
}

#[test]
fn index_templates_alone_do_not_keep_the_shards_in_the_bucket() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    blob.create_register("shards/templates/index/_root", b"t")
        .unwrap();
    start_with(&blob, (true, true, true)).expect("templates are no shard head");
    assert_eq!(
        blob.meter().count(S3Op::List),
        2,
        "one look at the catalog and one at the heads, once"
    );
}

#[test]
fn a_recorded_group_start_asks_the_bucket_nothing() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    start_with(&blob, (true, true, true)).unwrap();
    // A head the bucket holds after the record changes nothing.
    blob.create_register(&oss_cluster::heads::shard_head_key("", "logs", 0), b"h")
        .unwrap();
    let r = register(&blob);
    let mut buf = vec![0u8; 1 << 16];
    let read = r.read(&mut buf).unwrap();
    let before = blob.meter().total();
    settled(&blob, &r, read, (true, true, true), &mut buf).unwrap();
    assert_eq!(
        blob.meter().total(),
        before,
        "no request past the start read"
    );
}

/// Plants a record of `pairs` as an earlier binary that knew only those
/// keys wrote it.
fn plant(blob: &Arc<Emulator>, pairs: &[(&str, &str)]) {
    let r = register(blob);
    let mut buf = vec![0u8; 1 << 16];
    let read = r.read(&mut buf).unwrap();
    r.set_once_each(pairs, read, &mut buf).unwrap();
}

fn held(blob: &Arc<Emulator>, key: &str) -> Option<oss_format::Setting> {
    register(blob)
        .read(&mut vec![0u8; 1 << 16])
        .unwrap()
        .settings
        .get(key)
        .cloned()
}

fn value(v: &str) -> Option<oss_format::Setting> {
    Some(oss_format::Setting::Value(v.to_owned()))
}

#[test]
fn a_cluster_recorded_before_the_shards_record_keeps_its_shards_on_blob() {
    for shards in [false, true] {
        let blob = Arc::new(Emulator::new(1 << 20, 3));
        plant(
            &blob,
            &[(FORMED, "group+members"), (MEMBERS_FORMED, "group")],
        );
        let (puts, listed) = (
            blob.meter().count(S3Op::Put),
            blob.meter().count(S3Op::List),
        );
        let started = start_with(&blob, (true, true, shards));
        if shards {
            let refused = started.unwrap_err();
            assert!(refused.contains("shards.backend [group]"), "{refused}");
        } else {
            started.expect("an older record starts");
        }
        assert_eq!(held(&blob, SHARDS_FORMED), value("blob"), "shards={shards}");
        assert_eq!(
            blob.meter().count(S3Op::Put) - puts,
            1,
            "the third key, once"
        );
        assert_eq!(
            blob.meter().count(S3Op::List),
            listed,
            "an earlier record: the bucket is not asked"
        );
        let before = blob.meter().total();
        assert_eq!(start_with(&blob, (true, true, shards)).is_ok(), !shards);
        assert_eq!(
            blob.meter().count(S3Op::Put) + blob.meter().count(S3Op::List),
            puts + 1 + listed,
            "nothing more written or listed"
        );
        assert!(blob.meter().total() > before, "the start read only");
    }
}

#[test]
fn a_family_missing_beside_an_earlier_record_reads_as_blob() {
    // A binary that knew only the catalog recorded it; its nodes keep their
    // leases in the bucket.
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    plant(&blob, &[(FORMED, "group")]);
    let (heads, lists) = (
        blob.meter().count(S3Op::Head),
        blob.meter().count(S3Op::List),
    );
    let refused = start_with(&blob, (true, true, false)).unwrap_err();
    assert_eq!(
        (
            blob.meter().count(S3Op::Head),
            blob.meter().count(S3Op::List)
        ),
        (heads, lists),
        "an earlier record: the bucket is not asked"
    );
    assert!(refused.contains("node leases on [blob]"), "{refused}");
    assert_eq!(held(&blob, MEMBERS_FORMED), value("blob"));
    start_with(&blob, (true, false, false)).expect("leases on blob start");
    // Also when the earlier record is learnt only from a lost write.
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    let r = register(&blob);
    let mut buf = vec![0u8; 1 << 16];
    let stale = r.read(&mut buf).unwrap();
    plant(&blob, &[(FORMED, "group")]);
    let refused = settled(&blob, &r, stale, (true, true, false), &mut buf).unwrap_err();
    assert!(refused.contains("node leases on [blob]"), "{refused}");
}

#[test]
fn the_catalog_record_names_every_later_family_on_the_group() {
    for (homes, record) in [
        ((false, false, false), "blob"),
        ((true, false, false), "group"),
        ((true, true, false), "group+members"),
        ((true, true, true), "group+members+shards"),
    ] {
        let blob = Arc::new(Emulator::new(1 << 20, 3));
        start_with(&blob, homes).unwrap();
        assert_eq!(held(&blob, FORMED), value(record), "{homes:?}");
    }
    // A binary that compares only the catalog's record refuses a cluster
    // keeping a later family on the group; one that knows every family
    // refuses a record naming a family it does not know.
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    plant(
        &blob,
        &[
            (FORMED, "group+members+shards+plugins"),
            (MEMBERS_FORMED, "group"),
            (SHARDS_FORMED, "group"),
        ],
    );
    let refused = start_with(&blob, (true, true, true)).unwrap_err();
    assert!(refused.contains("another binary version"), "{refused}");
}

#[test]
fn a_group_shards_start_stores_the_ebs_switch_on_once() {
    use super::keep_ebs_on;
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    let r = register(&blob);
    let mut buf = vec![0u8; 1 << 16];
    let held = r.read(&mut buf).unwrap().settings;
    assert!(
        !keep_ebs_on(&r, false, &held, &mut buf).unwrap(),
        "blob shards: nothing"
    );
    assert!(keep_ebs_on(&r, true, &held, &mut buf).unwrap());
    let held = r.read(&mut buf).unwrap().settings;
    assert_eq!(
        crate::copies_setting::STORAGE_EBS_ENABLED.get(&held),
        Ok(true)
    );
    // The switches read at start are stored with it (metadata-on-state AC-55).
    for key in super::EBS_ONLY_SWITCHES {
        assert_eq!(
            oss_types::settings::Source::value(&held, key),
            Some("true"),
            "{key}"
        );
    }
    let puts = blob.meter().count(S3Op::Put);
    assert!(
        !keep_ebs_on(&r, true, &held, &mut buf).unwrap(),
        "stored: no write"
    );
    assert_eq!(blob.meter().count(S3Op::Put), puts);
}

// docs/specs/metadata-on-state AC-55
#[test]
fn a_switch_the_register_sets_is_kept_and_only_the_unset_ones_are_stored() {
    use super::keep_ebs_on;
    use oss_types::settings::Source;
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    let r = register(&blob);
    let mut buf = vec![0u8; 1 << 16];
    r.update(
        &[("serverless.copies.holder.enabled", Some("false"))],
        &mut buf,
    )
    .unwrap();
    let held = r.read(&mut buf).unwrap().settings;
    assert!(keep_ebs_on(&r, true, &held, &mut buf).unwrap());
    let held = r.read(&mut buf).unwrap().settings;
    assert_eq!(
        held.value("serverless.copies.holder.enabled"),
        Some("false")
    );
    assert_eq!(
        held.value("serverless.wal.node_log.quorum.enabled"),
        Some("true")
    );
}

// docs/specs/metadata-on-state AC-55
#[test]
fn the_switches_an_all_ebs_cluster_needs_read_true_until_the_register_sets_them() {
    use oss_types::settings::Source;
    let mut stored = std::collections::BTreeMap::new();
    stored.insert(
        "serverless.wal.node_log.quorum.enabled".to_owned(),
        "false".to_owned(),
    );
    let on = super::EbsOnlyDefaults {
        held: &stored,
        shards: true,
    };
    assert_eq!(
        on.value("serverless.wal.node_log.quorum.replica.enabled"),
        Some("true")
    );
    assert_eq!(on.value("serverless.copies.holder.enabled"), Some("true"));
    assert_eq!(
        on.value("serverless.wal.node_log.quorum.enabled"),
        Some("false"),
        "the register wins"
    );
    assert_eq!(on.value("serverless.storage.ebs.enabled"), None);
    let listed = on.with_prefix("serverless.wal.node_log.quorum.");
    assert_eq!(
        listed,
        vec![
            ("serverless.wal.node_log.quorum.enabled", "false"),
            ("serverless.wal.node_log.quorum.replica.enabled", "true"),
        ]
    );
    let off = super::EbsOnlyDefaults {
        held: &stored,
        shards: false,
    };
    assert_eq!(off.value("serverless.copies.holder.enabled"), None);
    assert_eq!(off.with_prefix("serverless.copies.").len(), 0);
    // The names are the settings' own.
    assert!(super::EBS_ONLY_SWITCHES.contains(&crate::copies_setting::HOLDER_ENABLED.key()));
    assert!(super::EBS_ONLY_SWITCHES.contains(&crate::quorum_log_setting::ENABLED.setting().key));
    assert!(
        super::EBS_ONLY_SWITCHES
            .contains(&crate::quorum_log_setting::REPLICA_ENABLED.setting().key)
    );
}

// docs/specs/stock-ebs AC-1
#[test]
fn a_stock_members_bucket_is_recorded_and_refused_to_serverless_nodes_and_back() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    start_stock(&blob).expect("the first member records");
    start_stock(&blob).expect("a second member starts");
    let held = register(&blob).read(&mut vec![0u8; 1 << 16]).unwrap();
    assert_eq!(held.settings.get(FORMED), value("blob+stock").as_ref());
    let refused = start(&blob, false).unwrap_err();
    assert!(
        refused.contains("stock cluster") && refused.contains("serverless.node.coordination"),
        "{refused}"
    );
    // A bucket a serverless node formed is not a member's.
    let serverless = Arc::new(Emulator::new(1 << 20, 3));
    start(&serverless, false).expect("a serverless node records");
    let refused = start_stock(&serverless).unwrap_err();
    assert!(
        refused.contains("serverless cluster") && refused.contains("serverless.node.coordination"),
        "{refused}"
    );
}
