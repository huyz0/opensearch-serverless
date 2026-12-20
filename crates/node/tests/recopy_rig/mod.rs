//! Helpers of the re-copy measurement (`ebs_recopy_measure`): disk use,
//! documents, stats sums and a retried request.

use std::path::Path;

use crate::probe::number;
use crate::suite_rig::Cluster;

/// Bytes of the files under `dir`, recursively.
pub fn du(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => du(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// A document of `bytes` hexadecimal characters drawn from `seed`: little
/// for a codec to compress beyond half.
pub fn doc(seed: &mut u64, bytes: usize) -> String {
    let mut out = String::with_capacity(bytes + 16);
    out.push_str("{\"t\":\"");
    while out.len() < bytes {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        out.push_str(&format!("{:016x}", *seed));
    }
    out.push_str("\"}");
    out
}

/// `check`'s answer, or `false` when its request found no reply within the
/// client's 30 s read timeout (a fill's refresh through the gate can take
/// longer at the pace), so the wait asks again.
pub fn answered(check: impl FnOnce() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or(false)
}

/// The `serverless_copies` stats of every live node, joined.
pub fn copies_stats(cluster: &Cluster) -> Vec<String> {
    cluster
        .live()
        .into_iter()
        .map(|s| {
            cluster
                .call(s, "GET", "/_nodes/_local/stats/serverless_copies", None)
                .text()
        })
        .collect()
}

/// The sum over `stats` of the first `field` after `after`.
pub fn summed(stats: &[String], after: &str, field: &str) -> u64 {
    stats.iter().filter_map(|t| number(t, after, field)).sum()
}

/// Of `index`'s shards that the records of `nodes` (id, zone) name, how
/// many are named, and how many no node outside zone `lost` names: those a
/// zone's loss leaves with no holder.
pub fn bare_after(
    cluster: &Cluster,
    nodes: &[(&str, &str)],
    index: &str,
    lost: &str,
) -> (usize, usize) {
    let mut kept: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
    for (id, zone) in nodes {
        for (shard, named) in cluster.holdings(id) {
            if named.as_deref() == Some(index) {
                let survives = kept.entry(shard).or_insert(false);
                *survives |= *zone != lost;
            }
        }
    }
    (kept.len(), kept.values().filter(|s| !**s).count())
}
