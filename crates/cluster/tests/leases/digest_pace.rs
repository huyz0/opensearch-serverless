//! The lease digest written twice a renewal period from a fleet size
//! (docs/specs/zone-loss-takeover Z21).

use oss_cluster::{LeaseConfig, Membership};

use crate::{Fleet, ids, lease};

fn cfg() -> LeaseConfig {
    LeaseConfig {
        ttl_millis: 60_000,
        max_members: 16,
        conditional_deletes: false,
    }
}

/// `n` nodes enrolled and refreshed once, the digest fast from `fast_min`.
fn fleet(f: &Fleet, n: usize, fast_min: usize) -> Vec<Membership> {
    let nodes: Vec<_> = (0..n).map(|_| f.node_with(cfg())).collect();
    for (i, node) in nodes.iter().enumerate() {
        node.set_digest_fast_min_members(fast_min);
        node.renew(&lease(&format!("n{i}"))).unwrap();
    }
    for node in &nodes {
        node.refresh().unwrap();
    }
    nodes
}

#[test]
fn the_writer_is_due_a_sixth_of_a_lifetime_after_its_write_and_asking_costs_nothing() {
    let f = Fleet::new();
    let nodes = fleet(&f, 3, 3);
    // n0 wrote the digest at its refresh; n0 observes three members now.
    nodes[0].refresh().unwrap();
    let before = f.total();
    assert!(!nodes[0].digest_due());
    f.clock.advance(9_999);
    assert!(!nodes[0].digest_due());
    f.clock.advance(1);
    assert!(nodes[0].digest_due());
    assert!(!nodes[1].digest_due(), "only the writer");
    assert_eq!(f.total(), before, "no request");
}

#[test]
fn below_the_fleet_size_or_at_zero_the_digest_keeps_its_usual_pace() {
    for fast_min in [0, 4] {
        let f = Fleet::new();
        let nodes = fleet(&f, 3, fast_min);
        nodes[0].refresh().unwrap();
        f.clock.advance(10_000);
        assert!(!nodes[0].digest_due(), "fast_min {fast_min}");
        assert_eq!(nodes[0].digest_fast_min_members(), fast_min);
    }
}

/// Reads of `id`'s lease so far.
fn lease_reads(f: &Fleet, id: &str) -> u64 {
    f.store
        .read_counts()
        .into_iter()
        .filter(|(_, k, _)| k.ends_with(&format!("lease-{id}")))
        .map(|(_, _, c)| c)
        .sum()
}

#[test]
fn the_writer_keeps_a_copy_until_its_owner_is_due_and_drops_a_dead_one_by_its_expiry() {
    let f = Fleet::new();
    // Fast from two members, so the pace holds once n2 has gone.
    let nodes = fleet(&f, 3, 2);
    // All renewed at the start; n2 then stops. n0 writes every 10 s.
    let at_start = lease_reads(&f, "n2");
    let mut live = Vec::new();
    for step in 1..=7 {
        f.clock.advance(10_000);
        nodes[0].renew(&lease("n0")).unwrap();
        nodes[1].renew(&lease("n1")).unwrap();
        assert!(nodes[0].digest_due(), "step {step}");
        live = ids(&nodes[0].refresh().unwrap().live)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let reads = lease_reads(&f, "n2") - at_start;
        match step {
            // n2 renewed 10 s ago: not due, kept without a read.
            1 => assert_eq!(reads, 0),
            // Due at 20 s: read, and every write after (it never renews).
            2 => assert_eq!(reads, 1),
            _ => {}
        }
    }
    // 70 s on, n2's lease has run out: the writer's view and digest drop
    // it, and a node that holds no copy does not see it live.
    assert_eq!(live, ["n0", "n1"]);
    let fresh = f.node_with(cfg());
    fresh.renew(&lease("n3")).unwrap();
    let refreshed = fresh.refresh().unwrap();
    assert_eq!(ids(&refreshed.live), ["n0", "n1", "n3"]);
}
