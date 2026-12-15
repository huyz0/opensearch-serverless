//! docs/specs/zone-loss-takeover Z9: the stand-down sample an observer takes
//! is ranked afresh under each salt, so no peer stays out of one observer's
//! sample for good, and it never names the observer or an excluded node.

use std::collections::HashSet;

use oss_cluster::lease::heartbeat::{HEARTBEAT_ROLE, sample_peers};
use oss_format::NodeLease;

fn live(n: usize) -> Vec<NodeLease> {
    (0..n)
        .map(|i| {
            let mut lease =
                NodeLease::new(&format!("n{i}"), "e", &format!("127.0.0.1:{}", 9300 + i), 0);
            lease.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
            lease
        })
        .collect()
}

#[test]
fn a_fresh_salt_samples_afresh_and_every_peer_is_sampled_in_time() {
    let live = live(40);
    let exclude: Vec<String> = ["n1", "n2", "n3"].map(str::to_owned).to_vec();
    let mut seen = HashSet::new();
    let mut samples = HashSet::new();
    for salt in 0..64 {
        let sample = sample_peers("n0", &live, &exclude, 20, salt);
        assert_eq!(sample.len(), 20);
        assert!(!sample.iter().any(|id| id == "n0" || exclude.contains(id)));
        assert_eq!(
            sample,
            sample_peers("n0", &live, &exclude, 20, salt),
            "a salt ranks the same"
        );
        seen.extend(sample.iter().cloned());
        let mut sorted = sample;
        sorted.sort();
        samples.insert(sorted);
    }
    assert_eq!(
        seen.len(),
        36,
        "every peer but the observer and the excluded"
    );
    assert_eq!(samples.len(), 64, "each salt gives its own sample");
}

#[test]
fn a_node_that_does_not_answer_heartbeats_is_never_sampled() {
    let mut live = live(10);
    live[5].set_roles(Vec::new());
    for salt in 0..32 {
        let sample = sample_peers("n0", &live, &[], 20, salt);
        assert_eq!(sample.len(), 8);
        assert!(!sample.iter().any(|id| id == "n5"));
    }
}
