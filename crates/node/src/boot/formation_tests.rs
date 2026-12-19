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

#[test]
fn a_cluster_recorded_before_the_shards_record_writes_it_once() {
    for (shards, lists) in [(false, 0), (true, 1)] {
        let blob = Arc::new(Emulator::new(1 << 20, 3));
        let r = register(&blob);
        let mut buf = vec![0u8; 1 << 16];
        let read = r.read(&mut buf).unwrap();
        r.set_once_each(
            &[(FORMED, "group"), (MEMBERS_FORMED, "group")],
            read,
            &mut buf,
        )
        .unwrap();
        let (puts, listed) = (
            blob.meter().count(S3Op::Put),
            blob.meter().count(S3Op::List),
        );
        start_with(&blob, (true, true, shards)).expect("an older record starts");
        assert_eq!(
            blob.meter().count(S3Op::Put) - puts,
            1,
            "the third key, once"
        );
        assert_eq!(
            blob.meter().count(S3Op::List) - listed,
            lists,
            "shards={shards}"
        );
        let before = blob.meter().total();
        start_with(&blob, (true, true, shards)).expect("recorded now");
        assert_eq!(
            blob.meter().count(S3Op::Put) + blob.meter().count(S3Op::List),
            puts + 1 + lists,
            "nothing more written or listed"
        );
        assert!(blob.meter().total() > before, "the start read only");
    }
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
    let puts = blob.meter().count(S3Op::Put);
    assert!(
        !keep_ebs_on(&r, true, &held, &mut buf).unwrap(),
        "stored: no write"
    );
    assert_eq!(blob.meter().count(S3Op::Put), puts);
}
