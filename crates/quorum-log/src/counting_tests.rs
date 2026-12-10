//! The counting disk (`#[cfg(test)]` only): a fixed sequence of calls and
//! its hand count.

use std::sync::Arc;

use super::{CountingDisk, DiskCount, DiskCounts, EBS_IO_BYTES};
use crate::disk::Disk;
use crate::mem_disk::MemDisk;

// docs/specs/ebs-cost-meter AC-3
#[test]
fn a_fixed_sequence_is_counted_exactly_and_both_iops_rules_match_a_hand_count() {
    let counts = Arc::new(DiskCounts::default());
    let disk = CountingDisk::new(Box::new(MemDisk::default()), Arc::clone(&counts));
    let file = disk.open("j", true).unwrap();
    let big = vec![1u8; usize::try_from(EBS_IO_BYTES).unwrap() + 1];
    file.append(b"small").unwrap();
    file.append(&big).unwrap();
    file.sync().unwrap();
    let mut buf = [0u8; 5];
    file.read_at(0, &mut buf).unwrap();
    assert_eq!(&buf, b"small");
    disk.sync_dir().unwrap();
    file.sync().unwrap();
    // Length, truncate and remove are not counted: their metadata reaches
    // the volume at a sync.
    assert_eq!(file.len().unwrap(), 5 + EBS_IO_BYTES + 1);
    file.truncate(5).unwrap();
    disk.open("gone", true).unwrap();
    disk.remove("gone").unwrap();
    let got = counts.get();
    assert_eq!(
        got,
        DiskCount {
            appends: 2,
            append_bytes: 5 + EBS_IO_BYTES + 1,
            reads: 1,
            read_bytes: 5,
            syncs: 2,
            dir_syncs: 1,
            // 1 for the small append, 2 for the one past 256 KiB.
            write_ios: 3,
            read_ios: 1,
        }
    );
    assert_eq!(got.optimistic_ops(), 4);
    assert_eq!(got.pessimistic_ops(), 7);
    // A failed call is counted too: the volume was asked.
    let before = counts.get();
    assert!(file.read_at(1 << 30, &mut buf).is_err());
    assert_eq!(
        counts.get().since(&before),
        DiskCount {
            reads: 1,
            read_bytes: 5,
            read_ios: 1,
            ..DiskCount::default()
        }
    );
}
