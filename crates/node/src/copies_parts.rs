//! The parts of the `serverless_copies` stats section a node's local
//! copies draw: the scrub's, the peer copies', the read-through's and the
//! sheds', the copies from an ebs ask's named sources, and the reads of
//! shards on node disks.

use std::sync::Arc;

use crate::local_copy::LocalCopies;

/// Each part under its name, `None` where it is not shown: the scrub's
/// once it read a cycle, the others once they counted anything.
pub(crate) fn local_parts(
    copies: Option<&Arc<LocalCopies>>,
) -> [(&'static str, Option<String>); 6] {
    let scrub = copies
        .map(|c| c.scrub_stats())
        .filter(|s| s.cycles.load(std::sync::atomic::Ordering::Relaxed) > 0)
        .map(|s| s.json());
    [
        ("scrub", scrub),
        (
            "peer_reads",
            copies.and_then(|c| c.peer_stats()).map(|s| s.json()),
        ),
        (
            "read_through",
            copies
                .and_then(|c| c.read_through_stats())
                .map(|s| s.json()),
        ),
        ("shed", copies.and_then(|c| c.shed_stats_json())),
        ("peer_hold", copies.and_then(|c| c.peer_hold().json())),
        (
            "on_disks_reads",
            copies
                .and_then(|c| c.on_disks_read_stats())
                .map(|s| s.json()),
        ),
    ]
}
