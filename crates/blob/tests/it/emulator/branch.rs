use super::*;
use oss_blob::{BlobError, CreateOutcome, SwapOutcome, branch::BranchStore};
use std::sync::Arc;

fn branch(e: &Arc<Emulator>, name: &str) -> BranchStore {
    BranchStore::open(Arc::clone(e) as _, name).unwrap()
}

fn create(e: &dyn BlobStore, key: &str, value: &[u8]) -> u64 {
    let SwapOutcome::Applied(g) = e.create_register(key, value).unwrap() else {
        panic!("not created")
    };
    g
}

#[test]
fn fork_checks_the_seal_once_and_drop_never_reuses_a_name() {
    let e = Arc::new(emulator());
    assert!(BranchStore::fork(&*e, "dev", "sealed/", None).is_err());
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "dev", "sealed/", None).unwrap();
    assert_counts(e.meter(), &[(S3Op::Put, 2), (S3Op::Head, 3)]);
    BranchStore::seal(&*e, "other/").unwrap();
    assert_eq!(
        BranchStore::fork(&*e, "dev", "other/", None),
        Err(BlobError::Conflict)
    );
    BranchStore::retire(&*e, "dev").unwrap();
    BranchStore::retire(&*e, "dev").unwrap();
    assert!(matches!(
        BranchStore::open(e.clone(), "dev"),
        Err(BlobError::NotFound)
    ));
    assert!(BranchStore::fork(&*e, "dev", "other/", None).is_err());
}

#[test]
fn inherited_register_first_cas_is_exclusive_and_a_whiteout_survives_restart() {
    let e = Arc::new(emulator());
    let source = create(&*e, "sealed/indices/logs", b"initial");
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "dev", "sealed/", Some("logs")).unwrap();
    let a = branch(&e, "dev");
    let b = branch(&e, "dev");
    let key = "indices/logs";
    let mut buf = [0; 64];
    for view in [&a, &b] {
        assert_eq!(
            view.read_register(key, &mut buf)
                .unwrap()
                .unwrap()
                .generation,
            source
        );
        assert!(matches!(
            view.create_register(key, b"duplicate").unwrap(),
            SwapOutcome::Conflict(_)
        ));
    }
    let SwapOutcome::Applied(child) = a.swap_register(key, source, b"edited").unwrap() else {
        panic!()
    };
    assert!(matches!(
        b.swap_register(key, source, b"stale").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    assert!(!b.delete_register(key, source).unwrap());
    assert!(a.delete_register(key, child).unwrap());
    let reopened = branch(&e, "dev");
    assert!(reopened.read_register(key, &mut buf).unwrap().is_none());
    assert!(reopened.head(key).unwrap().is_none());
    assert!(matches!(
        reopened.swap_register(key, source, b"late").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    let _ = create(&reopened, key, b"recreated");
    assert_eq!(
        e.read_register("sealed/indices/logs", &mut buf)
            .unwrap()
            .unwrap()
            .generation,
        source
    );
    assert_eq!(&buf[..7], b"initial");
}

fn ordinary(store: &dyn BlobStore, base: &str) -> [u64; 7] {
    let key = format!("{base}segments/a#id#0/manifest");
    let mut generation = create(store, &key, b"one");
    let counts = || S3Op::ALL.map(|op| store.meter().count(op));
    let before = counts();
    for ordinal in 1..=32 {
        for object in [
            format!("{base}nodelog/n/e=1/{ordinal}"),
            format!("{base}segments/a#id#0/t=2/{ordinal}.seg"),
            format!("{base}packs/n/e=1/{ordinal}"),
        ] {
            assert_eq!(
                store
                    .create_if_absent(&object, &mut SliceSource::new(b"bytes"), &mut [0; 16])
                    .unwrap(),
                CreateOutcome::Created
            );
        }
        let SwapOutcome::Applied(next) = store.swap_register(&key, generation, b"next").unwrap()
        else {
            panic!()
        };
        generation = next;
    }
    let after = counts();
    std::array::from_fn(|i| after[i].saturating_sub(before[i]))
}

#[test]
fn normal_branch_writes_add_no_request_of_any_kind() {
    let e = Arc::new(emulator());
    let expected = ordinary(&*e, "normal/");
    assert_eq!(expected, [0, 0, 0, 128, 0, 0, 0]);
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "dev", "sealed/", None).unwrap();
    assert_eq!(ordinary(&branch(&e, "dev"), ""), expected);
}

fn list(store: &dyn BlobStore, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let cursor = out.last().cloned();
        // LIST: exercise bounded explicit pagination.
        let page = store
            .list_prefix("indices/", cursor.as_deref(), max, &mut |name, _| {
                out.push(name.to_owned())
            })
            .unwrap();
        if !page.truncated {
            return out;
        }
        assert!(page.keys > 0);
    }
}

#[test]
fn paged_descriptor_listing_merges_overrides_masks_and_index_scope() {
    let e = Arc::new(emulator());
    for i in 0..150 {
        create(&*e, &format!("sealed/indices/{i:03}"), b"index");
    }
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    let view = branch(&e, "all");
    for i in 10..94 {
        view.delete(&format!("indices/{i:03}")).unwrap();
    }
    let expected: Vec<_> = (0..150)
        .filter(|n| !(10..94).contains(n))
        .map(|n| format!("indices/{n:03}"))
        .collect();
    for size in [1, 3, 64, 1000] {
        assert_eq!(list(&view, size), expected);
    }
    BranchStore::fork(&*e, "dev", "sealed/", Some("003")).unwrap();
    let dev = branch(&e, "dev");
    create(&dev, "indices/zzz", b"new");
    assert_eq!(list(&dev, 1), ["indices/003", "indices/zzz"]);
    assert!(
        dev.read_register("indices/001", &mut [0; 32])
            .unwrap()
            .is_none()
    );
}

#[test]
fn ranged_reads_share_bytes_without_exposing_parent_runtime_state() {
    let e = Arc::new(emulator());
    let key = "segments/logs#u#0/t=1/data";
    let mut buf = [0; 16];
    e.put(
        &format!("sealed/{key}"),
        &mut SliceSource::new(b"abc"),
        &mut buf,
    )
    .unwrap();
    create(&*e, "sealed/cluster/members/lease-n", b"live");
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "dev", "sealed/", Some("logs")).unwrap();
    let view = branch(&e, "dev");
    assert!(view.head("cluster/members/lease-n").unwrap().is_none());
    let mut bytes = Vec::new();
    view.get(
        key,
        ByteRange::From { start: 1, len: 2 },
        &mut buf,
        &mut |chunk: &[u8]| {
            bytes.extend_from_slice(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(bytes, b"bc");
    view.delete_many(&[key]).unwrap();
    assert_eq!(e.head(&format!("sealed/{key}")).unwrap().unwrap().len, 3);
    assert!(view.validate_key("../other").is_err());
    assert!(BranchStore::fork(&*e, "../dev", "sealed/", None).is_err());
    assert!(BranchStore::fork(&*e, "dev", "branch-store-v1/dev/", None).is_err());
}

#[test]
fn branch_raw_reads_and_deletes_respect_masks() {
    let e = Arc::new(emulator());
    let key = "indices/docs";
    let g = create(&*e, "sealed/indices/docs", b"parent");
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    let view = branch(&e, "all");
    assert_eq!(
        &get_all(&view, key, ByteRange::Full).unwrap()[8..],
        b"parent"
    );
    assert!(view.validate_key(key).is_ok());
    assert!(
        view.create_if_absent(key, &mut SliceSource::new(b"x"), &mut [0; 8])
            .is_err()
    );
    assert!(view.swap_register(key, g, b"").is_err());
    assert!(!view.delete_register(key, 0).unwrap());
    assert!(matches!(
        view.swap_register(key, g, b"branch").unwrap(),
        SwapOutcome::Applied(_)
    ));
    let mut bytes = Vec::new();
    view.get(key, ByteRange::Full, &mut [0; 2], &mut |chunk: &[u8]| {
        assert!(chunk.len() <= 2);
        bytes.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(&bytes[8..], b"branch");
    let range = ByteRange::From { start: 7, len: 3 };
    assert_eq!(get_all(&view, key, range).unwrap(), bytes[7..10]);
    let mut buf = [0; 64];
    let child = view
        .read_register(key, &mut buf)
        .unwrap()
        .unwrap()
        .generation;
    assert_ne!(child, g);
    assert!(matches!(
        branch(&e, "all")
            .swap_register(key, child, b"edited")
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
    view.delete_many(&[key]).unwrap();
    view.delete(key).unwrap();
    for range in [range, ByteRange::Full, ByteRange::From { start: 8, len: 1 }] {
        assert_eq!(
            view.get(key, range, &mut buf, &mut |_: &[u8]| panic!()),
            Err(BlobError::NotFound)
        );
    }
    let lease = create(&view, "runtime/lease", b"local");
    assert!(view.delete_register("runtime/lease", lease).unwrap());
    assert_eq!(e.meter().count(S3Op::List), 0);
}

#[test]
fn branch_inheritance_and_cleanup_are_scoped() {
    let e = Arc::new(emulator());
    let pack = "packs/old/e=00000000000000000001/00000000000000000001";
    let data = [
        pack,
        "shards/fe-logs#3",
        "templates/index/_version",
        "shards/templates/index/_root",
        "buckets/one/manifest",
        "cluster/config/settings",
        // A branch carries its source's security (ADR 0216).
        "shards/security/internalusers/_root",
        "security/roles/_version",
    ];
    let control = [
        "packs/old/ledger",
        "packs/index/seeded",
        "shards/00-logs#invalid",
    ];
    for k in data.into_iter().chain(control) {
        create(&*e, &format!("sealed/{k}"), b"base");
    }
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    let view = branch(&e, "all");
    for k in data {
        assert!(view.head(k).unwrap().is_some(), "{k}");
    }
    for k in control {
        assert!(view.head(k).unwrap().is_none(), "{k}");
    }
    assert!(view.check_pack_writer("old").is_err());
    assert!(view.check_pack_writer("..").is_err());
    view.check_pack_writer("new").unwrap();
    for i in 0..70 {
        put(&view, &format!("packs/new/{i}"), b"file");
    }
    let mut seen = Vec::new();
    // LIST: GC must see only local objects.
    view.list_prefix("packs/", Some("packs/new/68"), 20, &mut |key, _| {
        seen.push(key.to_owned())
    })
    .unwrap();
    assert_eq!(
        seen,
        ["packs/new/69", "packs/new/7", "packs/new/8", "packs/new/9"]
    );
    view.age_millis("packs/new/0").unwrap();
    view.delete("packs/new/1").unwrap();
    assert_eq!(BranchStore::purge(&*e, "all"), Err(BlobError::Conflict));
    BranchStore::retire(&*e, "all").unwrap();
    BranchStore::purge(&*e, "all").unwrap();
    assert!(
        e.head("branch-store-v1/all/objects/packs/new/0")
            .unwrap()
            .is_none()
    );
    BranchStore::purge(&*e, "all").unwrap();
    assert!(e.head(&format!("sealed/{pack}")).unwrap().is_some());
    assert_eq!(e.meter().count(S3Op::List), 6);
}

#[test]
fn invalid_mounts_and_registers_fail_closed() {
    let e = Arc::new(emulator());
    assert!(BranchStore::sealed(&*e, "branch-store-v1/all/").is_err());
    assert!(BranchStore::sealed(&*e, "BRANCH-store-v1. /all/").is_err());
    for s in ["/", "a/../b/", "a", "", &"a".repeat(256)] {
        assert!(BranchStore::seal(&*e, s).is_err());
    }
    for (name, record) in [
        ("broken", b"x".as_slice()),
        ("utf8", &[255]),
        ("nested", b"branch-store-v1/\n"),
    ] {
        create(&*e, &format!("branch-store-v1/{name}/root"), record);
        assert!(BranchStore::open(e.clone(), name).is_err());
    }
    create(&*e, "sealed/indices/docs", b"data");
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    let view = branch(&e, "all").with_adapter(|_, _, buf, _| Ok(buf.len() + 1));
    assert!(view.read_register("indices/docs", &mut [0; 8]).is_err());
    put(&*e, "branch-store-v1/all/objects/indices/docs", b"bad");
    assert!(get_all(&view, "indices/docs", ByteRange::Full).is_err());
    assert!(view.create_register("indices/docs", b"value").is_err());
    // LIST: invalid prefixes never reach the store.
    assert!(view.list_prefix("../", None, 1, &mut |_, _| {}).is_err());
    assert_eq!(e.meter().count(S3Op::List), 0);
}

#[test]
fn cluster_branch_advances_the_current_bucket_stripe_independently() {
    let e = Arc::new(emulator());
    let g = create(&*e, "sealed/bucket-open/3", b"80000");
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    BranchStore::fork(&*e, "one", "sealed/", Some("logs")).unwrap();
    let view = branch(&e, "all");
    let key = "bucket-open/3";
    let mut buf = [0; 32];
    assert!(
        branch(&e, "one")
            .read_register(key, &mut buf)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        view.read_register(key, &mut buf)
            .unwrap()
            .unwrap()
            .generation,
        g
    );
    assert_eq!(&buf[..5], b"80000");
    assert!(matches!(
        view.swap_register(key, g, b"80001").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(
        &get_all(&view, key, ByteRange::Full).unwrap()[8..],
        b"80001"
    );
    assert_eq!(
        &get_all(&*e, "sealed/bucket-open/3", ByteRange::Full).unwrap()[8..],
        b"80000"
    );
    assert_eq!(e.meter().count(S3Op::List), 0);
}

#[test]
fn branch_publication_after_cache_eviction_matches_direct() {
    fn workload(store: &dyn BlobStore, prefix: &str) -> [u64; 7] {
        let first = format!("{prefix}segments/logs#0#0/manifest");
        let generation = create(store, &first, b"before");
        for n in 1..=10_001 {
            create(
                store,
                &format!("{prefix}segments/logs#{n}#0/manifest"),
                b"value",
            );
        }
        let before = S3Op::ALL.map(|op| store.meter().count(op));
        assert!(matches!(
            store.swap_register(&first, generation, b"after").unwrap(),
            SwapOutcome::Applied(_)
        ));
        let after = S3Op::ALL.map(|op| store.meter().count(op));
        std::array::from_fn(|i| after[i].saturating_sub(before[i]))
    }
    let e = Arc::new(emulator());
    BranchStore::seal(&*e, "sealed/").unwrap();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    let direct = workload(&*e, "normal/");
    assert_eq!(workload(&branch(&e, "all"), ""), direct);
}

#[test]
#[ignore = "explicit ten-million-index capacity run"]
fn branch_ten_million_indices() {
    let e = Arc::new(Emulator::new(4 << 30, 1));
    let mut buf = [0; 256];
    for n in 0..10_000_000 {
        let name = format!("logs-{n:07}");
        let body =
            format!("abcdefgh{{\"name\":\"{name}\",\"uuid\":\"id-{n}\",\"number_of_shards\":1}}");
        e.put(
            &format!("sealed/indices/{name}"),
            &mut SliceSource::new(body.as_bytes()),
            &mut buf,
        )
        .unwrap();
    }
    BranchStore::seal(&*e, "sealed/").unwrap();
    let before = e.meter().total();
    BranchStore::fork(&*e, "all", "sealed/", None).unwrap();
    let view = branch(&e, "all");
    assert_eq!(e.meter().total(), before.saturating_add(3));
    BranchStore::fork(&*e, "one", "sealed/", Some("logs-5000000")).unwrap();
    let one = branch(&e, "one");
    assert_eq!(e.meter().total(), before.saturating_add(6));
    assert!(
        one.read_register("indices/logs-5000000", &mut buf)
            .unwrap()
            .is_some()
    );
    assert!(
        one.read_register("indices/logs-9999999", &mut buf)
            .unwrap()
            .is_none()
    );
    for key in ["logs-0000000", "logs-5000000", "logs-9999999"] {
        assert!(
            view.read_register(&format!("indices/{key}"), &mut buf)
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(e.meter().count(S3Op::List), 0);
    assert_eq!(ordinary(&view, ""), [0, 0, 0, 128, 0, 0, 0]);
}
