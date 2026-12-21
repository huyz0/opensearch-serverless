//! What a replica of the rig holds, read live.

use oss_quorum_log::ReadRange;

use super::Rig;

/// Every entry `node` holds of `epoch`, read live.
pub(in crate::quorum_log) fn held(
    rig: &Rig,
    node: &str,
    epoch: u64,
    to: u64,
) -> Vec<(u64, Vec<u8>)> {
    held_from(rig, node, epoch, 0, to)
}

/// Every entry `node` holds of `epoch` from `from` to `to`, read live.
pub(in crate::quorum_log) fn held_from(
    rig: &Rig,
    node: &str,
    epoch: u64,
    from: u64,
    to: u64,
) -> Vec<(u64, Vec<u8>)> {
    let replica = rig.link.replica(node);
    let mut out = Vec::new();
    let read = replica
        .read_live(
            &ReadRange {
                writer: "w",
                epoch,
                from,
                to,
                max_bytes: 1 << 20,
                headers: false,
            },
            &mut out,
        )
        .unwrap();
    read.entries
        .into_iter()
        .map(|(n, r)| (n, out[r].to_vec()))
        .collect()
}

/// Whether `node` holds entry `n` of `epoch`.
pub(in crate::quorum_log) fn holds(rig: &Rig, node: &str, epoch: u64, n: u64) -> bool {
    let mut out = Vec::new();
    rig.link
        .replica(node)
        .read_live(
            &ReadRange {
                writer: "w",
                epoch,
                from: n,
                to: n,
                max_bytes: 1 << 20,
                headers: false,
            },
            &mut out,
        )
        .is_ok_and(|read| !read.entries.is_empty())
}
