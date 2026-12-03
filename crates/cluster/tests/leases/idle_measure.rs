//! Scratch measurement: an idle hour at the shipped timing (60 s lifetime,
//! renewing and refreshing every 20 s) for N nodes.
use crate::{Fleet, lease};
use oss_blob::S3Op;
use oss_cluster::lease::LeaseConfig;

fn hour(n: usize) {
    let fleet = Fleet::new();
    let cfg = LeaseConfig {
        ttl_millis: 60_000,
        max_members: 1024,
        conditional_deletes: false,
    };
    let ids: Vec<String> = (0..n).map(|i| format!("n{i:04}")).collect();
    let nodes: Vec<_> = ids.iter().map(|_| fleet.node_with(cfg)).collect();
    for (node, id) in nodes.iter().zip(&ids) {
        node.renew(&lease(id)).unwrap();
    }
    for node in &nodes {
        node.refresh().unwrap();
    }
    let mut tot = vec![(0u64, 0u64); n];
    for _ in 0..180 {
        fleet.clock.advance(20_000);
        for (i, (node, id)) in nodes.iter().zip(&ids).enumerate() {
            let (g, p) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
            node.renew(&lease(id)).unwrap();
            node.refresh().unwrap();
            tot[i].0 += fleet.count(S3Op::Get) - g;
            tot[i].1 += fleet.count(S3Op::Put) - p;
        }
    }
    let (gets, puts): (u64, u64) = tot.iter().fold((0, 0), |a, c| (a.0 + c.0, a.1 + c.1));
    let max_g = tot.iter().map(|c| c.0).max().unwrap();
    let min_g = tot.iter().map(|c| c.0).min().unwrap();
    println!(
        "MEASURE n={n}: per-minute fleet GET {:.1} PUT {:.1}; per node avg GET {:.2} PUT {:.2}; digest-writer GET {:.1}/min, others GET {:.2}/min",
        gets as f64 / 60.0,
        puts as f64 / 60.0,
        gets as f64 / 60.0 / n as f64,
        puts as f64 / 60.0 / n as f64,
        max_g as f64 / 60.0,
        min_g as f64 / 60.0
    );
}

#[test]
#[ignore = "a measurement: about 7 minutes"]
fn measure_idle_hour_at_shipped_timing() {
    for n in [3, 100, 400] {
        hour(n);
    }
}
