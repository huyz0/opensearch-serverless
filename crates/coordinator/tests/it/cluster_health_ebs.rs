//! docs/specs/ebs-health AC-2, AC-3: what leases say of indices on node
//! disks makes health yellow or red, red winning.

use oss_coordinator::cluster::health::{
    Ebs, HeadRead, IndexInput, Short, Status, compute_with_ebs,
};

fn owned(n: u32) -> IndexInput {
    IndexInput::Shards(
        (0..n)
            .map(|s| (s, HeadRead::Owned { held: true }))
            .collect(),
    )
}

// docs/specs/ebs-health AC-2, AC-3
#[test]
fn the_cluster_takes_the_leases_status_without_an_index() {
    for status in [Status::Green, Status::Yellow, Status::Red] {
        let ebs = Ebs {
            cluster: status,
            per_index: &[],
        };
        let h = compute_with_ebs(Ok(3), &[], false, Short::default(), ebs);
        assert_eq!(h.status, status);
    }
    let short = Short {
        total: 2,
        per_index: &[],
    };
    let red = Ebs {
        cluster: Status::Red,
        per_index: &[],
    };
    let h = compute_with_ebs(Ok(3), &[], false, short, red);
    assert_eq!((h.status, h.short_shards), (Status::Red, 2), "red wins");
}

// docs/specs/ebs-health AC-2, AC-3
#[test]
fn each_index_takes_its_own_status_and_the_cluster_the_worst() {
    let inputs = [
        ("a".to_owned(), owned(2)),
        ("b".to_owned(), owned(1)),
        ("c".to_owned(), owned(1)),
    ];
    let ebs = Ebs {
        // Ignored when indices are asked about.
        cluster: Status::Red,
        per_index: &[Status::Green, Status::Yellow],
    };
    let h = compute_with_ebs(Ok(3), &inputs, false, Short::default(), ebs);
    let statuses: Vec<Status> = h.indices.iter().map(|(_, i)| i.status).collect();
    assert_eq!(statuses, [Status::Green, Status::Yellow, Status::Green]);
    assert_eq!(h.status, Status::Yellow);
    let lost = Ebs {
        cluster: Status::Green,
        per_index: &[Status::Red],
    };
    let short = Short {
        total: 0,
        per_index: &[1],
    };
    let h = compute_with_ebs(Ok(3), &inputs[..1], false, short, lost);
    assert_eq!(
        h.indices[0].1.status,
        Status::Red,
        "red over short's yellow"
    );
    assert_eq!(h.status, Status::Red);
    assert_eq!(h.active_shards, 2, "the shards still count as active");
}
