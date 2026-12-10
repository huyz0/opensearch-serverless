//! docs/specs/ebs-cost-meter AC-6: the disk operations and bytes a
//! replica spends on one acknowledged append, counted by `CountingDisk`
//! over a journal on the local file system.

use std::sync::Arc;

use oss_quorum_log::{Append, CountingDisk, DiskCounts, FsDisk, QuorumReplica};
use oss_testkit::{TempDir, budget};

// docs/specs/ebs-cost-meter AC-6
#[test]
fn one_acknowledged_append_costs_one_write_and_one_sync() {
    let dir = TempDir::new("quorum-disk-budget");
    let counts = Arc::new(DiskCounts::default());
    let disk = CountingDisk::new(
        Box::new(FsDisk::new(dir.path()).unwrap()),
        Arc::clone(&counts),
    );
    let replica = QuorumReplica::open(Box::new(disk)).unwrap();
    let frame = [7u8; 1024];
    let append = |ordinal: u64| Append {
        writer: "w",
        epoch: 1,
        incarnation: replica.incarnation(),
        start: 0,
        ordinal,
        lac: ordinal.checked_sub(1),
        trim: 0,
        bytes: &frame,
    };
    // The writer's first append also records its epoch.
    replica.append(&append(0)).unwrap();
    let before = counts.get();
    replica.append(&append(1)).unwrap();
    let spent = counts.get().since(&before);
    assert_eq!(
        (spent.appends, spent.syncs, spent.dir_syncs, spent.reads),
        (1, 1, 0, 0),
        "one write, one fsync, nothing read back"
    );
    budget::check(
        "ebs.quorum_log.replica_append.disk_ops",
        spent.pessimistic_ops(),
        "one acknowledged 1 KiB append in an open epoch, IOPS by the pessimistic rule (a sync counts one)",
    );
    budget::check(
        "ebs.quorum_log.replica_append.disk_bytes",
        spent.append_bytes,
        "one acknowledged 1 KiB append in an open epoch: the frame and its journal record header",
    );
}
