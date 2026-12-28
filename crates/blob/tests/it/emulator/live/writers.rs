//! Independent writer journals selected by the persisted rendezvous roster.
use super::*;
use oss_blob::emulator::hold::Release;
use std::time::Duration;

#[test]
fn dynamic_partitions_move_without_provisioning_or_a_warmup_scan() {
    use oss_blob::branch::live::{partition, publication_weight};
    let e = Arc::new(emulator());
    LiveStore::initialize_serverless(&*e, "main/").unwrap();
    let a = open(e.clone());
    let b = open(e.clone());
    assert!(a.partitioned());
    let p = i32::from(partition("east", 0));
    assert!(publication_weight("east", p) > publication_weight("west", p));
    let shard = (0..64)
        .find(|&n| i32::from(partition("logs", n)) == p)
        .unwrap();
    let k = format!("main/segments/logs#u#{shard}/manifest");
    let g = create(&a, &k, b"initial");
    let before = e.meter().total();
    for n in 0..32 {
        put(
            &a,
            &format!("main/packs/east/e=00000000000000000001/{n:020}"),
            b"pack",
        );
        put(
            &a,
            &format!("main/segments/logs#u#{shard}/t=1/{n}"),
            b"segment",
        );
        put(
            &b,
            &format!("main/packs/west/e=00000000000000000001/{n:020}"),
            b"pack",
        );
    }
    assert_eq!(e.meter().total() - before, 96);
    a.fork("before", None, |_| panic!()).unwrap();
    let before = e.meter().total();
    let SwapOutcome::Applied(mut next) = b.swap_register(&k, g, b"takeover").unwrap() else {
        panic!()
    };
    let cost = e.meter().total() - before;
    assert!(cost > 1 && cost < 16, "cold handoff cost {cost}");
    let before = e.meter().total();
    for _ in 0..32 {
        let SwapOutcome::Applied(g) = b.swap_register(&k, next, b"west").unwrap() else {
            panic!()
        };
        next = g;
    }
    assert_eq!(e.meter().total() - before, 32);
    assert!(matches!(
        a.swap_register(&k, g, b"stale").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    b.collect().unwrap();
    assert_eq!(read(&open(e).mount("before").unwrap(), &k[5..]), b"initial");
}

// Precompute the owner table for the current held lease slice. The test
// streams names through that table without building a ten-million-key map.
#[test]
#[ignore = "explicit autoscaling capacity run"]
fn branch_dynamic_ten_million() {
    use oss_blob::branch::live::{PARTITIONS, partition};
    let e = Arc::new(Emulator::new(12 << 30, 1));
    LiveStore::initialize_serverless(&*e, "main/").unwrap();
    let open = || LiveStore::open(e.clone(), "main/").unwrap();
    let nodes = ["east", "west", "north"];
    let stores = nodes.map(|_| open());
    let mut writes = 0;
    let mut warmup = 0;
    for (start, end, ids) in [
        (0, 2_000_000, &nodes[..1]),
        (2_000_000, 6_000_000, &nodes[..]),
        (6_000_000, 10_000_000, &nodes[1..]),
    ] {
        let mut owners = [0; PARTITIONS];
        for (p, slot) in owners.iter_mut().enumerate() {
            let winner = ids
                .iter()
                .max_by_key(|id| oss_blob::branch::live::publication_weight(id, p as i32))
                .unwrap();
            *slot = nodes.iter().position(|s| s == winner).unwrap();
        }
        let before = e.meter().total();
        if start > 0 {
            // Warm one path per partition on the new owner before measuring.
            let mut seen = [false; PARTITIONS];
            let mut left = PARTITIONS;
            for n in start..end {
                let name = format!("logs-{n:07}");
                let p = usize::from(partition(&name, 0));
                if !seen[p] {
                    stores[owners[p]]
                        .head(&format!("main/indices/{name}"))
                        .unwrap();
                    seen[p] = true;
                    left -= 1;
                    if left == 0 {
                        break;
                    }
                }
            }
            assert_eq!(left, 0);
        }
        warmup += e.meter().total() - before;
        let before = e.meter().total();
        for n in start..end {
            let name = format!("logs-{n:07}");
            let s = &stores[owners[usize::from(partition(&name, 0))]];
            assert!(matches!(
                s.create_register(&format!("main/indices/{name}"), b"descriptor")
                    .unwrap(),
                SwapOutcome::Applied(_)
            ));
        }
        writes += e.meter().total() - before;
    }
    assert_eq!(writes, 10_000_000);
    let cold = open();
    let before = e.meter().total();
    cold.fork("all", None, |_| panic!()).unwrap();
    let cluster = e.meter().total() - before;
    assert_eq!(cluster, 2 * PARTITIONS as u64 + 1);
    let before = e.meter().total();
    cold.fork("one", Some("logs-5000000"), |value| {
        assert_eq!(value, b"descriptor");
        Ok(())
    })
    .unwrap();
    println!(
        "10M descriptor writes={writes} warmup={warmup} cluster={cluster} index={}",
        e.meter().total() - before
    );
    let all = cold.mount("all").unwrap();
    let one = cold.mount("one").unwrap();
    for n in [0, 5_000_000, 9_999_999] {
        let key = format!("indices/logs-{n:07}");
        assert!(all.head(&key).unwrap().is_some());
        assert_eq!(one.head(&key).unwrap().is_some(), n == 5_000_000);
    }
}

#[test]
fn reject_incompatible_cursor_width_and_keep_replacement_packs_together() {
    let (e, a, _) = pair();
    let before = e.meter().total();
    for n in 0..16 {
        put(
            &a,
            &format!("main/packs/replacement/e=00000000000000000001/{n:020}"),
            b"data",
        );
    }
    assert_eq!(e.meter().total() - before, 16);
    let marker = "main/branch-live-v1";
    let mut buf = [0; 1024];
    let mut generation = e
        .read_register(marker, &mut buf)
        .unwrap()
        .unwrap()
        .generation;
    for positions in ["0", "0,0,0", "0,0\ncut:2:logs", "0,0\ncut:0,1,2:logs"] {
        let invalid =
            format!("0123456789abcdef0123456789abcdef\nwriters-v1:east,west\n{positions}\n");
        let SwapOutcome::Applied(g) = e
            .swap_register(marker, generation, invalid.as_bytes())
            .unwrap()
        else {
            panic!()
        };
        generation = g;
        assert!(LiveStore::open(e.clone(), "main/").is_err());
    }
}

#[test]
fn persistent_churn_conflicts_without_leaving_a_partial_pin() {
    let (e, a, b) = pair();
    let held = e.hold_next(S3Op::Head, 8);
    std::thread::scope(|scope| {
        let fork = scope.spawn(|| a.fork("retry", None, |_| panic!()));
        for (attempt, h) in held.iter().enumerate() {
            assert!(h.wait_arrived(Duration::from_secs(10)));
            if attempt % 2 == 0 {
                put(&a, "main/indices/logs0", b"east");
            } else {
                put(&b, "main/indices/logs6", b"west");
            }
            h.release(Release::Land);
        }
        assert_eq!(fork.join().unwrap(), Err(BlobError::Conflict));
    });
    assert!(a.mount("retry").is_err());
    a.fork("retry", None, |_| panic!()).unwrap();
}

#[test]
fn gc_shares_a_full_page_and_open_rejects_lost_pinned_slots() {
    let (e, a, b) = pair();
    for _ in 0..150 {
        put(&a, "main/indices/logs0", b"east")
    }
    let k = "main/indices/logs6";
    put(&b, k, b"one");
    put(&b, k, b"two");
    assert_eq!(b.collect().unwrap(), (128, 126));
    let slot = |rev| format!("main/live-journal-v2/01/{:020}", u64::MAX - rev);
    assert_eq!(e.head(&slot(1)).unwrap().unwrap().len, 32);
    put(&b, k, b"three");
    b.fork("pinned", None, |_| panic!()).unwrap();
    e.delete(&slot(3)).unwrap();
    assert!(LiveStore::open(e, "main/").is_err());
}

#[test]
fn separate_http_clients_publish_then_take_over_the_same_journal() {
    use oss_blob::{Credentials, S3Config, S3Store, emulator::http::S3Server};
    let e = Arc::new(emulator());
    let credentials = || Credentials::new("test-access", "test-secret");
    let server = S3Server::start(e.clone(), "test-bucket", "us-east-1", credentials()).unwrap();
    let client = || {
        Arc::new(
            S3Store::new(S3Config::new(
                &server.endpoint(),
                "test-bucket",
                "us-east-1",
                credentials(),
            ))
            .unwrap(),
        )
    };
    LiveStore::initialize_writers(&*client(), "main/", "east,west").unwrap();
    let east = open(client());
    let west = open(client());
    let k = "main/segments/logs0#u#0/manifest";
    let before = e.meter().total();
    let generation = std::thread::scope(|scope| {
        let first = scope.spawn(|| create(&east, k, b"east"));
        create(&west, "main/segments/logs0#u#1/manifest", b"west");
        first.join().unwrap()
    });
    assert_eq!(e.meter().total() - before, 2);
    let SwapOutcome::Applied(next) = west.swap_register(k, generation, b"takeover").unwrap() else {
        panic!()
    };
    assert!(matches!(
        east.swap_register(k, generation, b"late").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    let before = e.meter().total();
    assert!(matches!(
        west.swap_register(k, next, b"stable").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(e.meter().total() - before, 1);
    assert_eq!(read(&open(client()), k), b"stable");
}
fn open(store: Arc<dyn BlobStore>) -> LiveStore {
    LiveStore::open(store, "main/").unwrap()
}

fn pair() -> (Arc<Emulator>, LiveStore, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize_writers(&*e, "main/", "east,west").unwrap();
    (e.clone(), open(e.clone()), open(e))
}

#[test]
fn two_hosts_publish_shards_and_packs_without_shared_requests() {
    let (e, a, b) = pair();
    let before = e.meter().total();
    std::thread::scope(|threads| {
        for (shard, s, id) in [(0, &a, "east"), (1, &b, "west")] {
            threads.spawn(move || {
                create(s, &format!("main/shards/ff-logs0#{shard}"), b"head");
                let manifest = format!("main/segments/logs0#u#{shard}/manifest");
                let mut g = create(s, &manifest, b"first");
                for n in 0..128 {
                    put(
                        s,
                        &format!("main/segments/logs0#u#{shard}/t=1/{n}"),
                        b"file",
                    );
                    put(
                        s,
                        &format!("main/packs/{id}/e=00000000000000000001/{n:020}"),
                        b"pack",
                    );
                    let SwapOutcome::Applied(next) =
                        s.swap_register(&manifest, g, b"commit").unwrap()
                    else {
                        panic!()
                    };
                    g = next;
                }
            });
        }
    });
    assert_eq!(e.meter().total() - before, 2 * (2 + 128 * 3));
    let cold = open(e);
    for shard in 0..2 {
        assert_eq!(
            read(&cold, &format!("main/segments/logs0#u#{shard}/manifest")),
            b"commit"
        );
    }
}

#[test]
fn fork_retries_a_mixed_cut_then_gc_respects_both_journals() {
    let (e, a, b) = pair();
    let x = "main/indices/logs0";
    let y = "main/indices/logs6";
    let gx = create(&a, x, b"before");
    let gy = create(&b, y, b"before");
    let held = e.hold_next(S3Op::List, 2);
    std::thread::scope(|threads| {
        let fork = threads.spawn(|| a.fork("all", None, |_| panic!()));
        for h in &held {
            assert!(h.wait_arrived(Duration::from_secs(5)));
            if std::sync::Arc::ptr_eq(h, &held[0]) {
                h.release(Release::Land)
            }
        }
        a.swap_register(x, gx, b"after").unwrap();
        b.swap_register(y, gy, b"after").unwrap();
        held[1].release(Release::Land);
        fork.join().unwrap().unwrap();
    });
    a.fork("one", Some("logs6"), |v| {
        assert_eq!(v, b"after");
        Ok(())
    })
    .unwrap();
    a.delete(x).unwrap();
    b.delete(y).unwrap();
    assert_eq!(a.collect().unwrap(), (6, 2));
    let cold = open(e.clone());
    let all = cold.mount("all").unwrap();
    assert_eq!(read(&all, "indices/logs0"), b"after");
    assert_eq!(read(&all, "indices/logs6"), b"after");
    drop(all);
    cold.retire("all").unwrap();
    assert_eq!(cold.collect().unwrap(), (2, 1));
    assert_eq!(
        read(&open(e).mount("one").unwrap(), "indices/logs6"),
        b"after"
    );
    cold.retire("one").unwrap();
    assert_eq!(cold.collect().unwrap(), (2, 2));
}

#[test]
fn merged_pages_are_ordered_and_roster_is_mandatory() {
    let (e, a, b) = pair();
    assert!(LiveStore::open(e.clone(), "main/").is_ok());
    for ids in ["x,x", "one", "two,", "a,b/c"] {
        assert!(LiveStore::initialize_writers(&*e, "bad/", ids).is_err())
    }
    for n in 0..20 {
        create(
            if n % 2 == 0 { &a } else { &b },
            &format!("main/indices/{n:02}"),
            b"x",
        );
    }
    let cold = open(e);
    let mut keys: Vec<String> = Vec::new();
    loop {
        let after = keys.last().cloned();
        // LIST: sorted merge must preserve cursor and truncation across lanes.
        let page = cold
            .list_prefix("main/indices/", after.as_deref(), 3, &mut |k, _| {
                keys.push(k.to_owned())
            })
            .unwrap();
        if !page.truncated {
            break;
        }
    }
    assert!(
        keys.into_iter()
            .eq((0..20).map(|n| format!("main/indices/{n:02}")))
    );
}

#[test]
#[ignore = "explicit two-writer capacity run"]
fn ten_million_two_hosts() {
    let e = Arc::new(Emulator::new(12 << 30, 1));
    LiveStore::initialize_writers(&*e, "main/", "east,west").unwrap();
    let a = open(e.clone());
    let b = open(e.clone());
    let before = e.meter().total();
    std::thread::scope(|threads| {
        for (offset, s) in [(0, &a), (1, &b)] {
            threads.spawn(move || {
                for n in 0..10_000_000 {
                    let index = format!("logs-{n:07}");
                    let score = |id: &str| oss_blob::murmur3(&[id, "/", &index, "/0"]);
                    if usize::from(score("west") > score("east")) == offset {
                        create(s, &format!("main/indices/{index}"), b"descriptor");
                    }
                }
            });
        }
    });
    assert_eq!(e.meter().total() - before, 10_000_000);
    let cold = open(e.clone());
    let before = e.meter().total();
    cold.fork("all", None, |_| panic!()).unwrap();
    assert_eq!(e.meter().total() - before, 5);
    let before = e.meter().total();
    cold.fork("one", Some("logs-5000000"), |v| {
        assert_eq!(v, b"descriptor");
        Ok(())
    })
    .unwrap();
    println!(
        "10M publications, 5 cluster requests, {} scoped requests",
        e.meter().total() - before
    );
    assert!(e.meter().total() - before < 64);
    let all = cold.mount("all").unwrap();
    let one = cold.mount("one").unwrap();
    for n in [0, 5_000_000, 9_999_999] {
        let k = format!("indices/logs-{n:07}");
        assert_eq!(read(&all, &k), b"descriptor");
        assert_eq!(one.head(&k).unwrap().is_some(), n == 5_000_000);
    }
}
