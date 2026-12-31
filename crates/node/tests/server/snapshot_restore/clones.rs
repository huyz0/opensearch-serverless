use super::*;

const CLONE: &str = "/_snapshot/backups/daily/_clone/week";

#[test]
fn bounded_clone_snapshot_survives_source_snapshot_deletion() {
    let r = taken(true);
    let before = requests(&r);
    let cloned = send(&r, "PUT", CLONE, Some(TAKE));
    assert_eq!(cloned.status, 200, "{}", cloned.text());
    assert!(requests(&r).saturating_sub(before) <= 16);
    assert_ne!(send(&r, "PUT", CLONE, Some(TAKE)).status, 200);
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/daily", None).status,
        200
    );
    let restored = send(
        &r,
        "POST",
        &RESTORE.replace("daily", "week"),
        Some(r#"{"rename_pattern":"logs","rename_replacement":"copy"}"#),
    );
    assert_eq!(restored.status, 200, "{}", restored.text());
    let uuid = restored_uuid(&r, "copy");
    for shard in 0..2 {
        let at = ShardRef {
            index: "copy",
            uuid: &uuid,
            shard,
        };
        assert_eq!(
            read(&r, &format!("{}t=1/_0.si", at.base_path("").unwrap())),
            b"payload"
        );
    }
}

#[test]
fn bounded_clone_rejects_moved_source_commits() {
    let r = taken(true);
    let key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key("")
    .unwrap();
    let mut buf = vec![0; 65536];
    let read = r.store.read_register(&key, &mut buf).unwrap().unwrap();
    let changed = encode_manifest(2, Some("n2"), &[], -1, -1).unwrap();
    r.store
        .swap_register(&key, read.generation, &changed)
        .unwrap();
    let reply = send(&r, "PUT", CLONE, Some(TAKE));
    assert_eq!(reply.status, 409, "{}", reply.text());
    assert_eq!(send(&r, "GET", "/_snapshot/backups/week", None).status, 404);
    assert_eq!(
        send(&r, "GET", "/_snapshot/backups/daily", None).status,
        200
    );
}

#[test]
fn bounded_clone_copy_budget_and_independent_target() {
    let r = rig(true);
    live_index(&r, "src", "u2", 1, b"payload");
    let path = "/src/_clone/dest?max_copy_bytes=7";
    assert_eq!(send(&r, "PUT", path, None).status, 409);
    let mut buf = vec![0; 65536];
    let at = r.descriptors.resolve("src", &mut buf).unwrap();
    let oss_meta::Target::Index(mut record) = at.target else {
        panic!("source");
    };
    record.settings = br#"{"index.blocks.write":"true"}"#;
    r.descriptors
        .update(
            oss_meta::HeldAt::unsealed(at.generation),
            &record,
            &mut vec![0; 65536],
        )
        .unwrap()
        .unwrap();
    let puts = r.store.meter().count(S3Op::Put);
    assert_eq!(send(&r, "PUT", "/src/_clone/dest", None).status, 400);
    assert_eq!(send(&r, "PUT", &path.replace("=7", "=6"), None).status, 400);
    assert_eq!(r.store.meter().count(S3Op::Put), puts);
    let reply = send(&r, "PUT", path, None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let uuid = restored_uuid(&r, "dest");
    assert_ne!(uuid, "u2");
    let at = ShardRef {
        index: "dest",
        uuid: &uuid,
        shard: 0,
    };
    assert_eq!(
        read(&r, &format!("{}t=1/_0.si", at.base_path("").unwrap())),
        b"payload"
    );
    assert_ne!(send(&r, "PUT", path, None).status, 200);
    assert_eq!(restored_uuid(&r, "dest"), uuid);
}

#[test]
fn bounded_clone_failed_copy_removes_only_its_target() {
    let r = rig(true);
    live_index(&r, "src", "u2", 1, b"payload");
    let mut buf = vec![0; 65536];
    let at = r.descriptors.resolve("src", &mut buf).unwrap();
    let oss_meta::Target::Index(mut record) = at.target else {
        panic!("source");
    };
    record.settings = br#"{"index.blocks.write":"true"}"#;
    r.descriptors
        .update(
            oss_meta::HeldAt::unsealed(at.generation),
            &record,
            &mut vec![0; 65536],
        )
        .unwrap()
        .unwrap();
    let at = ShardRef {
        index: "src",
        uuid: "u2",
        shard: 0,
    };
    r.store
        .delete(&format!("{}t=1/_0.si", at.base_path("").unwrap()))
        .unwrap();
    let reply = send(&r, "POST", "/src/_clone/dest?max_copy_bytes=7", None);
    assert_ne!(reply.status, 200);
    assert!(r.descriptors.get("dest", &mut buf).unwrap().is_none());
    assert_eq!(restored_uuid(&r, "src"), "u2");
}
