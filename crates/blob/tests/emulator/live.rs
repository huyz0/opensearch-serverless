//! Source publication and branching through independent catalog connections.
mod checkpoint;
mod cost;
mod global;
mod logical;
mod reclaim;
mod recovery;
mod security;
mod versions;
mod wide;
mod writers;
use super::*;
use oss_blob::{
    BlobError, ChunkSource, SwapOutcome,
    branch::{BranchStore, live::LiveStore},
};
use std::sync::Arc;

fn catalog() -> (Arc<Emulator>, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize(&*e, "main/").unwrap();
    let live = LiveStore::open(e.clone(), "main/").unwrap();
    (e, live)
}
fn create(s: &dyn BlobStore, k: &str, value: &[u8]) -> u64 {
    let SwapOutcome::Applied(g) = s.create_register(k, value).unwrap() else {
        panic!("create")
    };
    g
}
fn read(s: &dyn BlobStore, k: &str) -> Vec<u8> {
    let mut buf = [0; 128];
    let r = s.read_register(k, &mut buf).unwrap().unwrap();
    buf[..r.len].to_vec()
}

#[test]
fn live_cuts_preserve_overwrites_deletes_and_independent_cas() {
    let (e, s) = catalog();
    let other = LiveStore::open(e.clone(), "main/").unwrap();
    let d = create(&s, "main/indices/logs", b"logs");
    create(&s, "main/indices/other", b"other");
    let manifest = "main/segments/logs#u#0/manifest";
    let segment = "main/segments/logs#u#0/t=1/file";
    put(&s, segment, b"before");
    let g = create(&s, manifest, b"original");
    let before = e.meter().total();
    s.fork("cluster", None, |_| panic!()).unwrap();
    assert_eq!(e.meter().total(), before + 3);
    other
        .fork("dev", Some("logs"), |bytes| {
            assert_eq!(bytes, b"logs");
            Ok(())
        })
        .unwrap();
    assert!(e.meter().total() <= before + 12);
    assert!(matches!(
        s.swap_register(manifest, g, b"merged").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert!(matches!(
        other.swap_register(manifest, g, b"late").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    assert!(!s.delete_register("main/indices/logs", d + 1).unwrap());
    assert!(s.delete_register("main/indices/logs", d).unwrap());
    s.delete(segment).unwrap();
    assert!(s.head(segment).unwrap().is_none());
    assert_eq!(read(&s, manifest), b"merged");
    s.collect().unwrap();
    drop(other);
    let again = LiveStore::open(e.clone(), "main/").unwrap();
    let c = again.mount("cluster").unwrap();
    let dev = s.mount("dev").unwrap();
    assert_eq!(read(&c, "indices/other"), b"other");
    assert!(dev.head("indices/other").unwrap().is_none());
    assert_eq!(read(&dev, "indices/logs"), b"logs");
    let mut keys = Vec::new();
    // LIST: explicit descriptor browsing must see deleted source indices.
    c.list_prefix("indices/", None, 9, &mut |k, _| keys.push(k.to_owned()))
        .unwrap();
    assert_eq!(keys, ["indices/logs", "indices/other"]);
    assert_eq!(
        get_all(&dev, &segment[5..], ByteRange::Full).unwrap(),
        b"before"
    );
    assert_eq!(read(&c, &manifest[5..]), b"original");
    assert!(matches!(
        s.mount("cluster")
            .unwrap()
            .swap_register(&manifest[5..], g, b"child")
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(read(&dev, &manifest[5..]), b"original");
    assert_eq!(read(&s, manifest), b"merged");
    assert_eq!(read(&s.mount("cluster").unwrap(), &manifest[5..]), b"child");
    assert!(s.purge("cluster").is_err());
    drop(c);
    s.retire("cluster").unwrap();
    s.purge("cluster").unwrap();
    assert!(s.mount("cluster").is_err());
    assert!(s.fork("cluster", None, |_| Ok(())).is_err());
    for _ in 0..3 {
        s.collect().unwrap();
    }
    assert_eq!(
        get_all(&dev, &segment[5..], ByteRange::Full).unwrap(),
        b"before"
    );
    drop(dev);
    s.retire("dev").unwrap();
    let deleted: usize = (0..3).map(|_| s.collect().unwrap().1).sum();
    assert_eq!(deleted, 3);
}

#[test]
fn live_validation_uses_captured_descriptor_and_fails_closed() {
    let (e, s) = catalog();
    assert!(LiveStore::open(Arc::new(emulator()), "main/").is_err());
    assert!(LiveStore::open(e.clone(), "missing/").is_err());
    assert!(LiveStore::initialize(&*e, "main/").is_err());
    assert!(BranchStore::sealed(&*e, "main/").is_err());
    assert!(BranchStore::seal(&*e, "main/").is_err());
    assert!(s.fork("missing", Some("logs"), |_| Ok(())).is_err());
    let g = create(&s, "main/indices/logs", b"logs");
    assert_eq!(
        s.fork("moved", Some("logs"), |_| {
            s.swap_register("main/indices/logs", g, b"new")?;
            Ok(())
        }),
        Ok(())
    );
    assert_eq!(read(&s.mount("moved").unwrap(), "indices/logs"), b"logs");
    assert!(s.retire("missing").is_err());
    assert!(s.head("other/indices/logs").is_err());
}

#[test]
fn live_writes_cost_one_put_and_fork_never_waits_for_the_upload() {
    let (e, s) = catalog();
    let other = LiveStore::open(e.clone(), "main/").unwrap();
    let k = "main/segments/logs#u#0/t=1/file";
    put(&s, k, b"old");
    struct During<'a>(&'a LiveStore, bool);
    impl ChunkSource for During<'_> {
        fn len(&self) -> u64 {
            3
        }
        fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
            if self.1 {
                return Ok(0);
            }
            self.0.fork("racing", None, |_| Ok(()))?;
            self.1 = true;
            buf[..3].copy_from_slice(b"new");
            Ok(3)
        }
        fn rewind(&mut self) -> BlobResult<()> {
            self.1 = false;
            Ok(())
        }
    }
    let before = e.meter().total();
    let puts = e.meter().count(S3Op::Put);
    s.put(k, &mut During(&other, false), &mut [0; 16]).unwrap();
    let manifest = "main/segments/logs#u#0/manifest";
    let mut g = create(&s, manifest, b"start");
    for i in 0..32 {
        for key in [
            format!("main/nodelog/node/{i}"),
            format!("main/segments/logs#u#0/t=2/{i}"),
        ] {
            assert_eq!(
                s.create_if_absent(&key, &mut SliceSource::new(b"x"), &mut [0; 16])
                    .unwrap(),
                oss_blob::CreateOutcome::Created
            );
        }
        let SwapOutcome::Applied(next) = s.swap_register(manifest, g, b"published").unwrap() else {
            panic!()
        };
        g = next;
    }
    assert_eq!(e.meter().total() - before, 101);
    assert_eq!(e.meter().count(S3Op::Put) - puts, 99);
    assert_eq!(
        get_all(&other.mount("racing").unwrap(), &k[5..], ByteRange::Full).unwrap(),
        b"old"
    );
    assert_eq!(get_all(&s, k, ByteRange::Full).unwrap(), b"new");
}

#[test]
fn live_gc_revisits_pins_in_pages() {
    let (_, s) = catalog();
    let keys = [
        "main/packs/node/e=00000000000000000001/00000000000000000001",
        "main/shards/aa-logs#0",
        "main/bucket-open/1",
        "main/templates/index/_version",
        "main/cluster/config/settings",
        "main/shards/templates/abc/_root",
        "main/buckets/s01-3/manifest",
        "main/runtime/lease",
    ];
    for k in keys {
        put(&s, k, b"value");
    }
    for n in 0..128 {
        put(&s, &format!("main/indices/{n}"), b"descriptor");
    }
    s.fork("all", None, |_| Ok(())).unwrap();
    s.delete_many(&keys).unwrap();
    for n in 0..128 {
        s.delete(&format!("main/indices/{n}")).unwrap();
    }
    assert_eq!(s.collect().unwrap(), (128, 0));
    let child = s.mount("all").unwrap();
    child.check_pack_writer("fresh").unwrap();
    assert!(child.check_pack_writer("node").is_err());
    for k in &keys[..7] {
        assert!(child.head(&k[5..]).unwrap().is_some());
    }
    assert!(child.head("runtime/lease").unwrap().is_none());
    let mut names = Vec::new();
    // LIST: check a historical range after the source deleted the entire page.
    let page = child
        .list_prefix("indices/", Some("indices/1"), 2, &mut |k, _| {
            names.push(k.to_owned())
        })
        .unwrap();
    assert!(page.truncated);
    assert_eq!(names, ["indices/10", "indices/100"]);
    drop(child);
    s.retire("all").unwrap();
    put(&s, "main/runtime/lease", b"live");
    assert!(s.age_millis("main/runtime/lease").unwrap().is_some());
    assert_eq!((0..3).map(|_| s.collect().unwrap().1).sum::<usize>(), 135);
    assert_eq!(
        get_all(&s, "main/runtime/lease", ByteRange::Full).unwrap(),
        b"live"
    );
}

#[test]
fn live_collection_fences_stalled_fork_and_stale_writer() {
    let (e, s) = catalog();
    let other = LiveStore::open(e.clone(), "main/").unwrap();
    let k = "main/indices/logs";
    let g = create(&s, k, b"old");
    assert_eq!(
        s.fork("late", Some("logs"), |_| {
            s.swap_register(k, g, b"new")?;
            assert_eq!(s.collect()?.1, 1);
            Ok(())
        }),
        Err(BlobError::Conflict)
    );
    assert!(s.mount("late").is_err());
    put(&other, "main/indices/next", b"ok");
    assert_eq!(read(&other, k), b"new");
}

#[test]
fn live_racing_publishers_have_one_winner_and_reclaim_the_other_upload() {
    let (e, s) = catalog();
    let other = LiveStore::open(e.clone(), "main/").unwrap();
    let key = "main/indices/one";
    let g = create(&s, key, b"start");
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let handles = [&s, &other].map(|store| {
            scope.spawn(|| {
                barrier.wait();
                store.swap_register(key, g, b"winner").unwrap()
            })
        });
        handles.map(|h| h.join().unwrap())
    });
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, SwapOutcome::Applied(_)))
            .count(),
        1
    );
    assert_eq!(read(&s, key), b"winner");
    assert!(s.collect().unwrap().1 >= 1);
}

#[test]
fn live_failed_collection_restart_and_missing_objects_fail_closed() {
    let (e, s) = catalog();
    assert!(LiveStore::open(e.clone(), "relative").is_err());
    let k = "main/indices/x";
    put(&s, k, b"first");
    put(&s, k, b"second");
    e.fail_next(S3Op::Put, 1);
    assert!(s.collect().is_err());
    let reopened = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(
        reopened.take_dirty(),
        "restart schedules unfinished collection"
    );
    assert_eq!(reopened.collect().unwrap(), (2, 1));
    assert_eq!(get_all(&reopened, k, ByteRange::Full).unwrap(), b"second");
    assert_eq!(reopened.collect().unwrap(), (0, 0));
    assert!(!reopened.take_dirty());
    reopened.request_collection();
    assert!(reopened.take_dirty());
    let slot = format!("main/live-journal-v2/{:020}", u64::MAX - 2);
    put(&*e, &slot, b"bad");
    let cold = LiveStore::open(e, "main/").unwrap();
    assert!(cold.read_register(k, &mut [0; 32]).is_err());
}

#[test]
fn logical_source_full_cycle_cost() {
    let e = Arc::new(oss_blob::Rounds::new(emulator()));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let base = e.meter().total();
    e.reset(std::time::Duration::from_millis(20));
    let key = "main/segments/logs#u#0/manifest";
    cost::exercise_cycle(&*e, &source, key);
    oss_testkit::budget::check(
        "branch.lifecycle.requests",
        e.meter().total() - base,
        &e.detail(),
    );
    let reopened = LiveStore::open(e, "main/").unwrap();
    assert_eq!(read(&reopened, key), [7]);
}

#[test]
#[ignore = "explicit capacity run"]
fn live_ten_million_indices() {
    let e = Arc::new(Emulator::new(12 << 30, 1));
    LiveStore::initialize(&*e, "main/").unwrap();
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    let start = std::time::Instant::now();
    let publications = e.meter().total();
    for n in 0..10_000_000 {
        create(&s, &format!("main/indices/logs-{n:07}"), b"descriptor");
    }
    println!("10M publications {:?}", start.elapsed());
    assert_eq!(e.meter().total() - publications, 10_000_000);
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    let before = e.meter().total();
    cold.fork("all", None, |_| panic!()).unwrap();
    assert_eq!(e.meter().total() - before, 3);
    let before = e.meter().total();
    cold.fork("one", Some("logs-5000000"), |v| {
        assert_eq!(v, b"descriptor");
        Ok(())
    })
    .unwrap();
    println!("index fork {} requests", e.meter().total() - before);
    assert!(e.meter().total() - before <= 64);
    let all = cold.mount("all").unwrap();
    let one = cold.mount("one").unwrap();
    for n in [0, 5_000_000, 9_999_999] {
        let k = format!("indices/logs-{n:07}");
        assert_eq!(read(&all, &k), b"descriptor");
        assert_eq!(one.head(&k).unwrap().is_some(), n == 5_000_000);
    }
    let direct = cost::publication_p99(&*e, "direct/segments/a#u#0/manifest");
    let source = cost::publication_p99(&s, "main/segments/a#u#0/manifest");
    let child = cost::publication_p99(&all, "segments/a#u#0/manifest");
    println!(
        "256 serial manifest swaps, emulator p99 ns direct={direct} live={source} child={child}"
    );
}

#[test]
fn live_recover_response_and_protect_referenced_paths() {
    let (e, s) = catalog();
    e.lose_response_next(S3Op::Put, 1);
    create(&s, "main/indices/a", b"one");
    create(&s, "main/indices/b", b"two");
    assert_eq!(read(&s, "main/indices/a"), b"one");
    assert!(BranchStore::seal(&*e, "live-child-v1/child/").is_err());
    let slot = format!("main/live-journal-v2/{:020}", u64::MAX - 2);
    let mut bytes = get_all(&*e, &slot, ByteRange::Full).unwrap();
    bytes[7] = 1;
    put(&*e, &slot, &bytes);
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(cold.collect().is_err());
    bytes[7] = 0;
    put(&*e, &slot, &bytes);
    e.delete(&format!("main/live-journal-v2/{:020}", u64::MAX - 1))
        .unwrap();
    assert!(cold.read_register("main/indices/a", &mut [0; 32]).is_err());
}

#[test]
fn live_scoped_cut_releases_unrelated_payloads_and_keeps_paths() {
    let (e, s) = catalog();
    create(&s, "main/indices/a", b"one");
    let key = "main/segments/b#id#0/data";
    put(&s, key, &[1; 32768]);
    s.fork("one", Some("a"), |_| Ok(())).unwrap();
    put(&s, key, b"new");
    assert_eq!(s.collect().unwrap(), (3, 1));
    let slot = format!("main/live-journal-v2/{:020}", u64::MAX - 2);
    assert!(e.head(&slot).unwrap().unwrap().len < 512);
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    assert_eq!(read(&cold.mount("one").unwrap(), "indices/a"), b"one");
    assert_eq!(
        get_all(&cold, key, ByteRange::From { start: 1, len: 1 }).unwrap(),
        b"e"
    );
    cold.retire("one").unwrap();
    assert_eq!(cold.collect().unwrap(), (1, 1));
    assert_eq!(e.head(&slot).unwrap().unwrap().len, 32);
}

#[test]
fn live_paginated_cold_tree_matches_sorted_map_under_churn() {
    let (e, s) = catalog();
    let mut map = std::collections::BTreeMap::new();
    for n in 0..450 {
        let name = format!("main/indices/é-{}", (n * 97) % 311);
        if n % 7 == 0 {
            s.delete(&name).unwrap();
            map.remove(&name);
        } else {
            let value = format!("item-{n}").into_bytes();
            put(&s, &name, &value);
            map.insert(name, value);
        }
    }
    while s.collect().unwrap().0 == 128 {}
    let cold = LiveStore::open(e, "main/").unwrap();
    let mut keys: Vec<String> = Vec::new();
    loop {
        let after = keys.last().cloned();
        // LIST: compare a sequence of bounded pages with the reference map.
        let page = cold
            .list_prefix("main/indices/", after.as_deref(), 9, &mut |k, _| {
                keys.push(k.to_owned())
            })
            .unwrap();
        if !page.truncated {
            break;
        }
    }
    assert!(keys.iter().eq(map.keys()));
    for (k, v) in map {
        assert_eq!(get_all(&cold, &k, ByteRange::Full).unwrap(), v)
    }
}

#[test]
fn termination_without_receipt_is_read_only_and_bounded() {
    let s = Arc::new(oss_blob::Rounds::new(emulator()));
    LiveStore::initialize(&*s, "main/").unwrap();
    let a = LiveStore::access_at(s.clone(), "main/").unwrap();
    s.reset(std::time::Duration::from_millis(20));
    let before = s.meter().total();
    assert_eq!(a.recover_host("missing"), Err(BlobError::Denied));
    let requests = s.meter().total() - before;
    oss_testkit::budget::check("branch.termination.missing.requests", requests, &s.detail());
    assert_eq!(s.depth(), 2);
}

#[test]
fn peer_takeover_without_pending_writes_is_bounded() {
    let s = Arc::new(oss_blob::Rounds::new(emulator()));
    LiveStore::initialize(&*s, "main/").unwrap();
    let a = LiveStore::access_at(s.clone(), "main/").unwrap();
    let header = format!("!p{:032x}.{:032x}\n", 1, 2);
    s.create_register("main/branch-live-v1-access", header.as_bytes())
        .unwrap();
    let observed = a.status().unwrap().generation;
    s.reset(std::time::Duration::from_millis(20));
    let before = s.meter().total();
    a.recover_policy(observed).unwrap();
    oss_testkit::budget::check(
        "branch.policy.takeover.requests",
        s.meter().total() - before,
        &s.detail(),
    );
    assert_eq!(s.depth(), 6);
    assert!(a.accepting().unwrap());
}
