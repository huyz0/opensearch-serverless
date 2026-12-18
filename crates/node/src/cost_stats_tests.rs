//! The `serverless_cost` section's shape (`#[cfg(test)]` only).

use std::sync::Arc;

use super::{CostParts, zeros};
use oss_quorum_log::{CountingDisk, Disk, FsDisk};

use crate::cost_tap::CostTap;

fn parse(json: &str) -> serde_json::Value {
    serde_json::from_str(json).unwrap()
}

// docs/specs/ebs-cost-meter AC-7
#[test]
fn zeros_carry_every_family_and_field() {
    let z = parse(&zeros());
    assert_eq!(z["state_ops"]["backend"], "object_store");
    assert_eq!(z["state_ops"]["swap"], 0);
    assert_eq!(z["state_group_ops"]["backend"], "state_group");
    assert_eq!(z["transport"]["cross_zone"]["sent"], 0);
    for part in ["quorum_log", "local_copies"] {
        assert_eq!(z["disk"][part]["iops_pessimistic"], 0, "{z}");
    }
    assert_eq!(z["disk"]["local_copies"]["pin_syncs"], 0);
}

// docs/specs/ebs-cost-meter AC-7
#[test]
fn each_count_lands_under_its_own_name() {
    let parts = CostParts::new(Arc::new(CostTap::new(Some("a"))));
    let copies = oss_blob::fs::DiskCount {
        writes: 1,
        write_bytes: 2,
        write_ios: 3,
        reads: 4,
        read_bytes: 5,
        read_ios: 6,
        syncs: 7,
        dir_syncs: 8,
    };
    let j = parse(&parts.json(Some((copies, 9))));
    let c = &j["disk"]["local_copies"];
    let got: Vec<u64> = [
        "writes",
        "write_bytes",
        "reads",
        "read_bytes",
        "syncs",
        "dir_syncs",
        "pin_syncs",
    ]
    .iter()
    .map(|k| c[k].as_u64().unwrap())
    .collect();
    assert_eq!(got, [1, 2, 4, 5, 7, 8, 9]);
    // I/Os 3 + 6, plus a write a pin append; then a sync each: 7 + 8 + 9.
    assert_eq!(c["iops_optimistic"], 18);
    assert_eq!(c["iops_pessimistic"], 18 + 7 + 8 + 9);
    let dir = oss_testkit::TempDir::new("cost-stats");
    let disk = CountingDisk::new(
        Box::new(FsDisk::new(dir.path()).unwrap()),
        parts.replica_disk(),
    );
    let file = disk.open("j", true).unwrap();
    file.append(&[1; 10]).unwrap();
    file.sync().unwrap();
    file.read_at(0, &mut [0; 3]).unwrap();
    disk.sync_dir().unwrap();
    let q = &parse(&parts.json(None))["disk"]["quorum_log"];
    let got: Vec<u64> = [
        "writes",
        "write_bytes",
        "reads",
        "read_bytes",
        "syncs",
        "dir_syncs",
        "iops_optimistic",
        "iops_pessimistic",
    ]
    .iter()
    .map(|k| q[k].as_u64().unwrap())
    .collect();
    assert_eq!(got, [1, 10, 1, 3, 1, 1, 2, 4]);
}

#[test]
fn registers_kept_on_the_group_count_under_their_own_backend() {
    use oss_blob::state::MemState;
    let parts = CostParts::new(Arc::new(CostTap::new(None)));
    let group = parts.metered(Arc::new(MemState::new(1 << 20)));
    group.create("k", b"v").unwrap();
    let j = parse(&parts.json(None));
    assert_eq!(j["state_ops"]["create"], 0, "{j}");
    assert_eq!(j["state_group_ops"]["create"], 1, "{j}");
}

// docs/specs/ebs-state-role AC-44
#[test]
fn state_groups_show_only_with_the_state_role_and_count_groups_down() {
    let parts = CostParts::new(Arc::new(CostTap::new(Some("a"))));
    assert!(parse(&parts.json(None)).get("state_groups").is_none());
    let health = Arc::new(crate::state_role::Health::default());
    parts.set_state_groups(Arc::clone(&health));
    health.went_down(2);
    let j = parse(&parts.json(None));
    assert_eq!(j["state_groups"]["down"], 1, "{j}");
    health.restarted(2);
    let j = parse(&parts.json(None));
    assert_eq!(j["state_groups"]["down"], 0);
    assert_eq!(j["state_groups"]["restarts"], 1);
}

// docs/specs/zone-loss-takeover AC-27
#[test]
fn members_reads_show_by_reason_once_set() {
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};
    let parts = CostParts::new(Arc::new(CostTap::new(Some("a"))));
    assert_eq!(parse(&zeros())["lease_reads"]["run_down"], 0);
    assert_eq!(parse(&parts.json(None))["lease_reads"]["direct"], 0);
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let config = LeaseConfig {
        ttl_millis: 60_000,
        max_members: 8,
        conditional_deletes: false,
    };
    let membership = Membership::new(store, "d/", Arc::new(SystemClock), config).unwrap();
    parts.set_lease_reads(&membership);
    membership.read("n1").unwrap();
    membership.read("n2").unwrap();
    let j = parse(&parts.json(None));
    assert_eq!(j["lease_reads"]["direct"], 2, "{j}");
    assert_eq!(j["lease_reads"]["index"], 0, "{j}");
    assert_eq!(parse(&zeros())["peer_view"]["taken"], 0);
    membership
        .lease_reads()
        .note_view(oss_cluster::lease::ViewCount::Served, 3);
    let j = parse(&parts.json(None));
    assert_eq!(j["peer_view"]["served"], 3, "{j}");
    assert_eq!(j["peer_view"]["taken_age_millis"], 0, "{j}");
}
