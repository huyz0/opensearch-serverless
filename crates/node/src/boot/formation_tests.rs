use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_meta::ClusterConfig;

use super::{Homes, bucket_catalog, bucket_members, settle};
use crate::settings::formed::{FORMED, MEMBERS_FORMED, reserved};

fn register(blob: &Arc<Emulator>) -> ClusterConfig {
    ClusterConfig::new(Arc::clone(blob) as Arc<dyn BlobStore>, "").unwrap()
}

fn start(blob: &Arc<Emulator>, group: bool) -> Result<(), String> {
    start_with(blob, (group, false))
}

/// A start with the catalog, and the leases, on the group or not.
fn start_with(blob: &Arc<Emulator>, (catalog, members): (bool, bool)) -> Result<(), String> {
    let r = register(blob);
    let mut buf = vec![0u8; 1 << 16];
    let read = r.read(&mut buf).unwrap();
    settled(blob, &r, read, (catalog, members), &mut buf)
}

/// `settle` for `blob`, the bucket asked through the real probes.
fn settled(
    blob: &Arc<Emulator>,
    r: &ClusterConfig,
    read: oss_meta::ConfigValue,
    (catalog, members): (bool, bool),
    buf: &mut [u8],
) -> Result<(), String> {
    let has_catalog = || bucket_catalog(blob.as_ref(), "");
    let has_members = || bucket_members(blob.as_ref(), "");
    let homes = Homes {
        catalog_on_group: catalog,
        members_on_group: members,
        bucket_catalog: &has_catalog,
        bucket_members: &has_members,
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
        settled(&blob, &r, read, (group, false), &mut buf).unwrap();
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
    assert!(!reserved("serverless.state.metadata.backend"));
}

#[test]
fn the_leases_backend_is_recorded_in_the_same_write_and_a_node_set_otherwise_is_refused() {
    let blob = Arc::new(Emulator::new(1 << 20, 3));
    start_with(&blob, (true, true)).expect("the first start records both");
    assert_eq!(
        blob.meter().count(S3Op::Put),
        1,
        "one write for both records"
    );
    start_with(&blob, (true, true)).expect("the same backends start");
    let refused = start_with(&blob, (true, false)).unwrap_err();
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
    let refused = start_with(&blob, (true, true)).unwrap_err();
    assert!(
        refused.contains("node leases in the object store"),
        "{refused}"
    );
    start_with(&blob, (true, false)).expect("leases on blob start");
}
