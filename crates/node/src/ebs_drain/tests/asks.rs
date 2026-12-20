//! docs/specs/ebs-drain AC-6 to AC-8: what a drain asks, of whom, and
//! when it lets a shard go.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

// docs/specs/ebs-drain AC-6
#[test]
fn ac6_a_shard_is_released_only_after_enough_copies_and_a_register_that_did_not_move() {
    // Stable: asked once over (1, 5), read twice, released.
    let link = Link::confirming();
    let (run, held, commits) = one(vec![commit(1, 5)], &link);
    run.drain.run();
    assert_eq!(link.keys(), [(1, 5)]);
    assert_eq!(commits.reads.load(Ordering::SeqCst), 2);
    assert_eq!(held.released(), ["u1/0"]);

    // The register moved while asking: asked again over the new commit.
    let link = Link::confirming();
    let (run, held, _) = one(vec![commit(1, 5), commit(1, 6)], &link);
    run.drain.run();
    assert_eq!(link.keys(), [(1, 5), (1, 6)]);
    assert_eq!(held.released(), ["u1/0"]);

    // A holder keeps a newer generation: the register is read again.
    let link = Link::new(Box::new(|lease, r| {
        if r.generation == 5 {
            CopyConfirmResponse::Refused(Refusal::Stale)
        } else {
            CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            }
        }
    }));
    let (run, held, _) = one(vec![commit(1, 5), commit(1, 7)], &link);
    run.drain.run();
    assert_eq!(link.keys(), [(1, 5), (1, 7)]);
    assert_eq!(held.released(), ["u1/0"]);

    // A register that moves under every ask waits, and keeps its pins.
    let link = Link::confirming();
    let moving: Vec<Look> = (5..5 + 2 * crate::ebs_drain::MOVES as u64)
        .map(|g| commit(1, g))
        .chain(std::iter::once(Look::Wait(Waiting::Restoring)))
        .collect();
    let (run, held, commits) = one(moving, &link);
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Moving)
    );
    assert!(held.released().is_empty());
    assert_eq!(link.keys().len(), crate::ebs_drain::MOVES, "one ask a move");
    assert_eq!(
        commits.reads.load(Ordering::SeqCst),
        crate::ebs_drain::MOVES + 1
    );

    // A holder keeps a newer generation and the register did not move: a
    // commit that may still publish; the shard waits, asked once.
    let link = Link::new(Box::new(|_, _| {
        CopyConfirmResponse::Refused(Refusal::Stale)
    }));
    let (run, held, commits) = one(vec![commit(1, 5)], &link);
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Stale)
    );
    assert!(held.released().is_empty());
    assert_eq!(commits.reads.load(Ordering::SeqCst), 2);
}

// docs/specs/ebs-drain AC-7
#[test]
fn ac7_holders_other_than_the_drainer_are_asked_whole_lists_counted_by_the_mode() {
    // Hybrid: S3 is one copy in a zone of its own; one holder is enough.
    let link = Link::confirming();
    let (run, _, _) = one(vec![commit(1, 5)], &link);
    run.drain.run();
    let sent = link.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (node, request) = &sent[0];
    assert_ne!(node, "d", "never the drainer");
    assert_eq!(request.base, None, "a whole list");
    assert_eq!(request.index_name.as_deref(), Some("logs"));
    assert_eq!((request.index_uuid.as_str(), request.shard), ("u1", 0));
    assert_eq!(request.files, files(2).to_vec());

    // EBS-only: holders alone make two copies in two zones.
    let link = Link::confirming();
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", vec![commit(1, 5)])]);
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &commits,
        &Arc::default(),
        &link,
        (2, 2),
        false,
    );
    run.drain.run();
    let mut nodes: Vec<String> = link.sent().into_iter().map(|(n, _)| n).collect();
    nodes.sort();
    nodes.dedup();
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    assert!(!nodes.contains(&"d".to_owned()));
    assert_eq!(held.released(), ["u1/0"]);

    // Every holder refusing: short, waits as `fleet`, pins kept.
    let link = Link::new(Box::new(|_, _| {
        CopyConfirmResponse::Refused(Refusal::NoRoom)
    }));
    let (run, held, _) = one(vec![commit(1, 5)], &link);
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Fleet)
    );
    assert!(held.released().is_empty());
}

// docs/specs/ebs-drain AC-8
#[test]
fn ac8_sets_kept_above_the_published_commit_are_asked_too_in_generation_order() {
    let link = Link::confirming();
    let (run, held, _) = one(vec![commit(1, 5)], &link);
    held.keep("u1/0", (1, 4), files(1));
    held.keep("u1/0", (1, 5), files(2));
    held.keep("u1/0", (1, 6), files(3));
    held.keep("u1/0", (2, 6), files(4));
    run.drain.run();
    assert_eq!(
        link.keys(),
        [(1, 5), (1, 6), (2, 6)],
        "the published commit, then what may still publish; nothing below"
    );
    // Later asks of a holder that confirmed this drain are increments over
    // the key it confirmed.
    let sent = link.sent();
    assert_eq!(sent[0].1.base, None);
    assert_eq!(
        (sent[1].0.as_str(), sent[1].1.base),
        (sent[0].0.as_str(), Some((1, 5)))
    );
    assert_eq!(held.released(), ["u1/0"]);

    // A set above that cannot get its copies keeps the shard.
    let link = Link::new(Box::new(|lease, r| {
        if r.generation == 6 {
            CopyConfirmResponse::Refused(Refusal::NoRoom)
        } else {
            CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            }
        }
    }));
    let (run, held, _) = one(vec![commit(1, 5)], &link);
    held.keep("u1/0", (1, 6), files(3));
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Fleet)
    );
    assert!(held.released().is_empty());
}

// docs/specs/ebs-drain AC-8
#[test]
fn ac8_a_set_kept_at_the_published_key_joins_its_list() {
    // A writer's next commit over generation 5 has the published key: its
    // new extents go with the published ones in one whole list.
    let link = Link::confirming();
    let (run, held, _) = one(vec![commit(1, 5)], &link);
    let next: Arc<[CopyFile]> = vec![CopyFile {
        key: "seg/new".to_owned(),
        offset: 0,
        len: 7,
    }]
    .into();
    held.keep("u1/0", (1, 5), next);
    run.drain.run();
    let sent = link.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let mut want = files(2).to_vec();
    want.push(CopyFile {
        key: "seg/new".to_owned(),
        offset: 0,
        len: 7,
    });
    want.sort();
    assert_eq!(sent[0].1.files, want);
    assert_eq!(held.released(), ["u1/0"]);
}

// docs/specs/ebs-drain AC-7
#[test]
fn ac7_with_no_writer_copy_a_one_zone_cut_widens_to_the_whole_ranking() {
    // Twenty holders in zone b, one in c, the drainer in a: holders alone
    // must span two zones, so the ranking is not cut at the first eight
    // when they are all in b.
    let mut leases = vec![lease("d", "a"), lease("c1", "c")];
    leases.extend((0..20).map(|i| lease(&format!("b{i}"), "b")));
    let link = Link::confirming();
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", vec![commit(1, 5)])]);
    let run = drain_over(
        leases,
        &held,
        FakeQuiet::quiet(),
        &commits,
        &Arc::default(),
        &link,
        (2, 2),
        false,
    );
    assert_eq!(run.drain.evacuate("u1/0", Some("logs")), Ok(()));
    let nodes: Vec<String> = link.sent().into_iter().map(|(n, _)| n).collect();
    assert!(nodes.contains(&"c1".to_owned()), "{nodes:?}");
}

// docs/specs/ebs-accept EA-v (AC-7)
#[test]
fn a_shard_on_node_disks_counts_no_object_store_copy_and_names_its_sources() {
    let link = Link::confirming();
    let on_disks = Look::Commit {
        term: 1,
        generation: 5,
        files: files(2),
        on_disks: Some(Arc::from(vec!["c1".to_owned()])),
    };
    let (run, held, _) = one(vec![on_disks], &link);
    run.drain.run();
    assert_eq!(held.released(), ["u1/0"]);
    let sent = link.sent();
    // The rule's two copies in two zones from holders: the object store
    // holds none of it, though this drain counts it for hybrid shards.
    assert_eq!(sent.len(), 2, "{sent:?}");
    for (holder, ask) in &sent {
        // This draining node first, then the commit's holders.
        let want: Vec<&str> = ["d", "c1"].into_iter().filter(|s| s != holder).collect();
        assert_eq!(ask.sources[..want.len()], want, "{holder}");
    }
}
