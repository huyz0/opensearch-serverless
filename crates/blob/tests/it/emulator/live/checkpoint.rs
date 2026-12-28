//! A fork linearizes between sample and mark while publication continues.
use super::*;

#[test]
fn active_journals_advance_through_the_checkpoint_sweep() {
    let e = Arc::new(emulator());
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    let open = || LiveStore::open(e.clone(), "main/").unwrap();
    let coordinator = open();
    let peers = [open(), open()];
    let keys = ["main/indices/logs", "main/indices/orders"];
    let mut gens = [0; 2];
    for (i, p) in peers.iter().enumerate() {
        gens[i] = create(p, keys[i], b"before");
    }
    let before = e.meter().total();
    coordinator
        .fork_with_peers(
            "all",
            None,
            |_| panic!(),
            |message, answer| {
                for p in &peers {
                    answer(&p.checkpoint_message(message).unwrap());
                }
                if message[0] == 2 {
                    for _ in 0..32 {
                        for (i, p) in peers.iter().enumerate() {
                            let SwapOutcome::Applied(g) =
                                p.swap_register(keys[i], gens[i], b"ongoing").unwrap()
                            else {
                                panic!()
                            };
                            gens[i] = g;
                        }
                    }
                }
            },
        )
        .unwrap();
    assert_eq!(e.meter().total() - before, 64 + 34);
    let all = open().mount("all").unwrap();
    for k in ["indices/logs", "indices/orders"] {
        assert_eq!(read(&all, k), b"before");
        assert_eq!(read(&coordinator, &format!("main/{k}")), b"ongoing");
    }
}
fn setup() -> (Arc<Emulator>, LiveStore, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize_wide(&*e, "main/").unwrap();
    (
        e.clone(),
        LiveStore::open(e.clone(), "main/").unwrap(),
        LiveStore::open(e, "main/").unwrap(),
    )
}

#[test]
fn a_legacy_catalog_has_no_peer_gate() {
    let (_, legacy) = catalog();
    assert!(
        legacy
            .fork_with_peers("none", None, |_| panic!(), |_, _| panic!())
            .is_err()
    );
    assert!(legacy.checkpoint_message(&[1; 17]).is_err());
}

#[test]
fn malformed_lane_numbers_or_short_replies_do_not_authorize_a_cut() {
    let (_, coordinator, p) = setup();
    create(&p, "main/indices/logs", b"created");
    let fork = coordinator.fork_with_peers(
        "none",
        None,
        |_| panic!(),
        |msg, answer| {
            let mut response = p.checkpoint_message(msg).unwrap();
            if msg[0] == 1 {
                response[1] ^= 1;
                answer(&response);
                response[1] ^= 1;
                response[17..19].copy_from_slice(&u16::MAX.to_le_bytes());
                answer(&response);
                answer(&response[..18]);
            }
        },
    );
    assert_eq!(fork, Err(BlobError::Conflict));
}

#[test]
fn a_missing_post_pivot_slot_or_reply_cannot_hide_a_publication() {
    let (e, coordinator, p) = setup();
    let k = "main/indices/logs";
    create(&p, k, b"before");
    let rogue = LiveStore::open(e.clone(), "main/").unwrap();
    for n in 0..3 {
        let result = coordinator.fork_with_peers(
            "cut",
            None,
            |_| panic!(),
            |msg, reply| {
                let response = p.checkpoint_message(msg).unwrap();
                if msg[0] != 3 || n == 0 {
                    reply(&response)
                } else {
                    let mut stale = response.clone();
                    stale[1] ^= 1;
                    reply(&stale);
                    reply(&response[..18]);
                    let restarted = LiveStore::open(e.clone(), "main/").unwrap();
                    assert!(restarted.checkpoint_message(msg).is_err());
                }
                if msg[0] == 2 {
                    if n == 0 {
                        put(&rogue, k, b"unseen");
                    }
                    put(&p, k, b"late");
                }
            },
        );
        assert_eq!(result, Err(BlobError::Conflict));
        assert!(coordinator.mount("cut").is_err());
    }
    coordinator
        .fork_with_peers(
            "cut",
            None,
            |_| panic!(),
            |msg, reply| reply(&p.checkpoint_message(msg).unwrap()),
        )
        .unwrap();
}

#[test]
fn abandoned_sample_never_blocks_and_a_stale_mark_is_rejected() {
    let (e, _, p) = setup();
    assert!(p.checkpoint_message(&[]).is_err());
    let mut msg = [1; 17];
    p.checkpoint_message(&msg).unwrap();
    assert!(p.checkpoint_message(&msg).is_err());
    let before = e.meter().total();
    let start = std::time::Instant::now();
    let g = create(&p, "main/indices/logs", b"live");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "publication waited for the coordinator"
    );
    assert_eq!(e.meter().total() - before, 1);
    msg[1] = 2;
    p.checkpoint_message(&msg).unwrap();
    msg[0] = 2;
    msg[1] = 1;
    assert!(p.checkpoint_message(&msg).is_err());
    msg[1] = 2;
    std::thread::scope(|scope| {
        let write = scope.spawn(|| p.swap_register("main/indices/logs", g, b"next"));
        let start = std::time::Instant::now();
        assert!(matches!(write.join().unwrap(), Ok(SwapOutcome::Applied(_))));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        p.checkpoint_message(&msg).unwrap();
    });
}

#[test]
fn collection_fences_a_coordinated_index_cut() {
    let (_, coordinator, p) = setup();
    let k = "main/indices/logs";
    create(&p, k, b"before");
    let result = coordinator.fork_with_peers(
        "index",
        Some("logs"),
        |v| {
            assert_eq!(v, b"before");
            assert_eq!(p.collect().unwrap().0, 1);
            Ok(())
        },
        |msg, reply| reply(&p.checkpoint_message(msg).unwrap()),
    );
    assert_eq!(result, Err(BlobError::Conflict));
    assert!(p.mount("index").is_err());
}

#[test]
fn a_mark_while_an_upload_is_pending_never_claims_it_as_post_pivot() {
    use oss_blob::emulator::hold::Release;
    let (e, coordinator, p) = setup();
    let held = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let write = scope.spawn(|| create(&p, "main/indices/logs", b"in flight"));
        assert!(held[0].wait_arrived(std::time::Duration::from_secs(5)));
        let result = coordinator.fork_with_peers(
            "cut",
            None,
            |_| panic!(),
            |msg, reply| {
                reply(&p.checkpoint_message(msg).unwrap());
                if msg[0] == 2 {
                    held[0].release(Release::Land);
                    while !write.is_finished() {
                        std::thread::yield_now();
                    }
                }
            },
        );
        assert_eq!(result, Err(BlobError::Conflict));
    });
}
#[test]
fn publishers_keep_moving_between_every_group_of_a_single_sweep() {
    use oss_blob::branch::live::Partitions;
    use oss_blob::emulator::hold::Release;
    let (e, coordinator, left) = setup();
    let right = LiveStore::open(e.clone(), "main/").unwrap();
    let names = [0, 4095].map(|wanted| {
        (0..4096)
            .find(|&n| Partitions::Wide.partition("logs", n) == wanted)
            .unwrap()
    });
    let keys = names.map(|n| format!("main/segments/logs#u#{n}/manifest"));
    let peers = [left, right];
    let mut generations = [
        create(&peers[0], &keys[0], b"old"),
        create(&peers[1], &keys[1], b"old"),
    ];
    let held = e.hold_next(S3Op::List, 32);
    let before = e.meter().total();
    std::thread::scope(|scope| {
        let fork = scope.spawn(|| {
            coordinator.fork_with_peers(
                "during",
                None,
                |_| panic!(),
                |msg, reply| {
                    for p in &peers {
                        reply(&p.checkpoint_message(msg).unwrap());
                    }
                },
            )
        });
        for page in held {
            assert!(page.wait_arrived(std::time::Duration::from_secs(5)));
            for (i, p) in peers.iter().enumerate() {
                let SwapOutcome::Applied(g) =
                    p.swap_register(&keys[i], generations[i], b"new").unwrap()
                else {
                    panic!()
                };
                generations[i] = g;
            }
            page.release(Release::Land);
        }
        fork.join().unwrap().unwrap();
    });
    assert_eq!(e.meter().total() - before, 34 + 64);
    let view = coordinator.mount("during").unwrap();
    for k in keys {
        assert_eq!(read(&view, &k[5..]), b"old");
    }
}

#[test]
fn an_unordered_gap_is_rejected_without_delaying_writes() {
    let (e, c, p) = setup();
    let key = "main/indices/logs";
    let mut generation = create(&p, key, b"start");
    let result = c.fork_with_peers(
        "gap",
        None,
        |_| panic!(),
        |msg, answer| {
            answer(&p.checkpoint_message(msg).unwrap());
            if msg[0] <= 2 {
                let start = e.meter().total();
                let SwapOutcome::Applied(n) = p.swap_register(key, generation, b"during").unwrap()
                else {
                    panic!()
                };
                generation = n;
                assert_eq!(e.meter().total() - start, 1);
            }
        },
    );
    assert_eq!(result, Err(BlobError::Conflict));
    assert!(c.mount("gap").is_err());
    assert_eq!(read(&c, key), b"during");
}

fn slots() -> Vec<String> {
    use oss_blob::branch::live::Partitions;
    let mut keys = vec![String::new(); 4096];
    for n in 0..4096 {
        let i = usize::from(Partitions::Wide.partition("hot", n));
        keys[i] = format!("main/segments/hot#u#{n}/manifest");
    }
    keys
}

#[test]
fn fully_proven_groups_need_no_list_even_after_a_peer_restart() {
    let (e, c, p) = setup();
    let keys = slots();
    let before = e.meter().total();
    let lists = e.meter().count(S3Op::List);
    c.fork_with_peers(
        "busy",
        None,
        |_| panic!(),
        |msg, answer| {
            answer(&p.checkpoint_message(msg).unwrap());
            if msg[0] == 2 {
                for k in &keys {
                    create(&p, k, b"new");
                }
            }
        },
    )
    .unwrap();
    assert_eq!(e.meter().total() - before, 4096 + 2);
    assert_eq!(e.meter().count(S3Op::List), lists);
    let restarted = LiveStore::open(e, "main/").unwrap();
    let cut = restarted.mount("busy").unwrap();
    assert!(cut.head(&keys[123][5..]).unwrap().is_none());
    assert_eq!(read(&restarted, &keys[123]), b"new");
}

#[test]
fn a_hot_group_probes_only_the_unresolved_successor() {
    let (e, c, p) = setup();
    let keys = slots();
    for _ in 0..1010 {
        put(&p, &keys[0], b"hot");
    }
    let heads = e.meter().count(S3Op::Head);
    let lists = e.meter().count(S3Op::List);
    c.fork_with_peers(
        "skew",
        None,
        |_| panic!(),
        |msg, answer| {
            answer(&p.checkpoint_message(msg).unwrap());
            if msg[0] == 2 {
                for k in &keys[1..127] {
                    create(&p, k, b"after");
                }
            }
        },
    )
    .unwrap();
    assert_eq!(e.meter().count(S3Op::Head) - heads, 1);
    assert_eq!(e.meter().count(S3Op::List) - lists, 32);
    let cut = c.mount("skew").unwrap();
    assert!(cut.head(&keys[0][5..]).unwrap().is_some());
    assert!(cut.head(&keys[1][5..]).unwrap().is_none());
}
