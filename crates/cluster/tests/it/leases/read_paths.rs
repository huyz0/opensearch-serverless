//! Each read of a members register counted by the path that made it
//! (docs/specs/zone-loss-takeover AC-27).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_cluster::{DeadReadPolicy, LeaseConfig, LeaseRead, Membership};
use oss_format::NodeLogEpoch;

use crate::leases::{Fleet, lease};

fn cfg() -> LeaseConfig {
    LeaseConfig {
        ttl_millis: 60_000,
        max_members: 16,
        conditional_deletes: false,
    }
}

/// Every read of a members register the store has served.
fn members_reads(f: &Fleet) -> u64 {
    f.store
        .read_counts()
        .into_iter()
        .filter(|(_, k, _)| k.contains("cluster/members/"))
        .map(|(_, _, c)| c)
        .sum()
}

/// Every read `node` counted, whatever the reason.
fn counted(node: &Membership) -> u64 {
    node.lease_reads().named().iter().map(|(_, c)| c).sum()
}

/// Runs `step` on `node` and checks that the reads it counted are the
/// reads the store served; gives the counts `step` added, by reason.
fn step(f: &Fleet, node: &Membership, step: impl FnOnce()) -> Vec<(&'static str, u64)> {
    step_with(f, node, 0, step)
}

/// The same, where `swaps` reads were made by the store itself: a swap
/// from a generation it has not seen reads the register first.
fn step_with(
    f: &Fleet,
    node: &Membership,
    swaps: u64,
    step: impl FnOnce(),
) -> Vec<(&'static str, u64)> {
    let before = node.lease_reads().named();
    let (store, own) = (members_reads(f), counted(node));
    step();
    assert_eq!(
        counted(node) - own + swaps,
        members_reads(f) - store,
        "every members read counted once"
    );
    node.lease_reads()
        .named()
        .iter()
        .zip(before)
        .map(|((name, now), (_, was))| (*name, now - was))
        .filter(|(_, c)| *c > 0)
        .collect()
}

#[test]
fn each_refresh_path_counts_its_lease_reads_apart() {
    let f = Fleet::new();
    let nodes: Vec<_> = (0..3).map(|_| f.node_with(cfg())).collect();
    for (i, node) in nodes.iter().enumerate() {
        node.renew(&lease(&format!("n{i}"))).unwrap();
    }
    // A first refresh holds no copy: every listed lease is unheld. With no
    // member observed yet each node writes the digest, reading it for its
    // generation.
    for node in &nodes[..2] {
        let first = step(&f, node, || {
            node.refresh().unwrap();
        });
        assert_eq!(first, [("unheld", 3), ("index", 1), ("digest", 1)]);
    }
    // 31 s on n1's copies have less than half a lifetime left: it reads
    // the digest, finds no later copy there, and reads each lease again.
    f.clock.advance(31_000);
    let run_down = step(&f, &nodes[1], || {
        nodes[1].refresh().unwrap();
    });
    assert_eq!(run_down, [("run_down", 3), ("index", 1), ("digest", 1)]);
    // The writer, due again, re-reads the copies it does not keep.
    let writer = step(&f, &nodes[0], || {
        nodes[0].refresh().unwrap();
    });
    assert_eq!(writer, [("writer", 3), ("index", 1), ("digest", 1)]);
    // One lease asked for by name.
    let direct = step(&f, &nodes[2], || {
        nodes[2].read("n0").unwrap();
    });
    assert_eq!(direct, [("direct", 1)]);
    assert_eq!(nodes[2].lease_reads().count(LeaseRead::Direct), 1);
}

#[test]
fn a_revocation_and_the_own_lease_count_as_theirs() {
    let f = Fleet::new();
    let nodes: Vec<_> = (0..2).map(|_| f.node_with(cfg())).collect();
    for (i, node) in nodes.iter().enumerate() {
        node.renew(&lease(&format!("n{i}"))).unwrap();
    }
    f.clock.advance(61_000);
    nodes[0].renew(&lease("n0")).unwrap();
    let revoke = step(&f, &nodes[0], || {
        assert!(nodes[0].revoke("n1", None));
    });
    assert_eq!(revoke, [("revoke", 1)]);
    // n1 renews over its revoked lease: the swap from the generation it
    // wrote reads the register first (the store saw n0's newer one), and
    // one read tells it the lease was revoked.
    let renew = step_with(&f, &nodes[1], 1, || {
        assert!(nodes[1].renew(&lease("n1")).is_err());
    });
    assert_eq!(renew, [("own", 1)]);
    // A second process under n0's id while n0's lease is live: its create
    // loses, and one read finds the other holder.
    let twin = f.node_with(cfg());
    twin.set_takeover_probe(false);
    let duplicate = step(&f, &twin, || {
        let other = oss_format::NodeLease::new("n0", "other", "b", 0);
        assert!(twin.renew(&other).is_err());
    });
    assert_eq!(duplicate, [("own", 1)]);
    let release = step(&f, &nodes[0], || {
        nodes[0].release("n0").unwrap();
    });
    assert_eq!(release, [("own", 1), ("index", 1)]);
}

fn logged(id: &str) -> oss_format::NodeLease {
    let mut l = lease(id);
    l.node_log = vec![EPOCH];
    l
}

const EPOCH: NodeLogEpoch = NodeLogEpoch {
    epoch: 7,
    trim: 0,
    landed: 0,
};

/// n0 and n1 renewed, n2 dead 20 s with an epoch named, n0 refreshed once.
fn with_dead(f: &Fleet) -> Vec<Membership> {
    let nodes: Vec<_> = (0..3).map(|_| f.node_with(cfg())).collect();
    nodes[0].renew(&lease("n0")).unwrap();
    nodes[1].renew(&lease("n1")).unwrap();
    nodes[2].renew(&logged("n2")).unwrap();
    f.clock.advance(80_000);
    nodes[0].renew(&lease("n0")).unwrap();
    nodes[1].renew(&lease("n1")).unwrap();
    nodes[0].refresh().unwrap();
    nodes
}

#[test]
fn a_dead_lease_named_lease_and_reaped_lease_count_as_theirs() {
    let f = Fleet::new();
    let nodes = with_dead(&f);
    // n0 found n2 dead last time and holds no copy: read again as dead.
    f.clock.advance(1_000);
    let dead = step(&f, &nodes[0], || {
        nodes[0].refresh().unwrap();
    });
    assert_eq!(dead, [("dead", 1), ("index", 1)]);
    // A suspect named to the refresh, not on the index, with no lease.
    let named = step(&f, &nodes[0], || {
        nodes[0].refresh_naming(&["n9".to_owned()]).unwrap();
    });
    assert_eq!(named, [("named", 1), ("dead", 1), ("index", 1)]);
    // With a policy n0 holds the dead copy, then reads it again once it
    // may reap its owner.
    let may_reap = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&may_reap);
    let policy: DeadReadPolicy = Arc::new(move |_, _| flag.load(Ordering::Relaxed));
    nodes[0].set_dead_read_policy(Some(policy));
    let held = step(&f, &nodes[0], || {
        nodes[0].refresh().unwrap();
    });
    assert_eq!(held, [("dead", 1), ("index", 1)]);
    let kept = step(&f, &nodes[0], || {
        nodes[0].refresh().unwrap();
    });
    assert_eq!(kept, [("index", 1)]);
    may_reap.store(true, Ordering::Relaxed);
    let reap = step(&f, &nodes[0], || {
        nodes[0].refresh().unwrap();
    });
    assert_eq!(reap, [("reap", 1), ("index", 1)]);
}

#[test]
fn a_reaper_a_dead_revocation_and_a_verdict_slot_count_as_theirs() {
    let f = Fleet::new();
    let nodes = with_dead(&f);
    let revoke = step(&f, &nodes[1], || {
        nodes[1].revoke_dead("n2", "en2");
    });
    // Revoked; its lease names epochs, so it stays listed: no index read.
    assert_eq!(revoke, [("revoke", 1)]);
    let forget = step(&f, &nodes[1], || {
        assert!(nodes[1].forget_node_log("n2", &[EPOCH]).unwrap());
    });
    assert_eq!(forget, [("forget", 1)]);
    let verdict = step(&f, &nodes[1], || {
        assert!(nodes[1].take_verdict_slot("n1", 3).unwrap());
    });
    assert_eq!(verdict, [("verdict", 1)]);
}
