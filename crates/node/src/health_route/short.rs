//! The shards writers hold back short of copies, as health reads them from
//! the leases it already holds (docs/specs/ebs-settings): no request.

use oss_format::NodeLease;

/// A live writer whose lease names shards short of copies.
pub(super) struct ShortWriter {
    node_id: String,
    ephemeral_id: String,
    shards: usize,
    /// Empty when the writer could not name every index.
    uuids: Vec<String>,
}

/// The writers among `live` (unexpired, unrevoked leases) naming shards short.
pub(super) fn writers<'a>(live: impl Iterator<Item = &'a NodeLease>) -> Vec<ShortWriter> {
    live.filter_map(|lease| {
        let short = lease.copies_short.as_ref().filter(|c| c.shards > 0)?;
        Some(ShortWriter {
            // ALLOC: one entry a writer with shards short, a few at most.
            node_id: lease.node_id.clone(),
            // ALLOC: as above.
            ephemeral_id: lease.ephemeral_id.clone(),
            shards: usize::try_from(short.shards).unwrap_or(usize::MAX),
            // ALLOC: as above, at most MAX_SHORT_UUIDS uuids.
            uuids: short.uuids.clone(),
        })
    })
    // ALLOC: one entry a writer with shards short.
    .collect()
}

/// Every writer's count, the unscoped answer.
pub(super) fn total(writers: &[ShortWriter]) -> usize {
    writers
        .iter()
        .fold(0usize, |sum, w| sum.saturating_add(w.shards))
}

/// Counts a shard whose head names `node` (and `ephemeral`, when it says)
/// as owner against each short writer it names: `owned` has one slot a
/// writer. A head still naming a restarted writer's old process does not
/// match; that writer takes its heads back before it next writes.
pub(super) fn note_owner(
    writers: &[ShortWriter],
    owned: &mut [usize],
    node: &str,
    ephemeral: Option<&str>,
) {
    for (writer, count) in writers.iter().zip(owned.iter_mut()) {
        if node == writer.node_id && ephemeral.is_none_or(|e| e == writer.ephemeral_id) {
            *count = count.saturating_add(1);
        }
    }
}

/// How many of index `uuid`'s `shards` are short, from `owned` (each short
/// writer's shards of the index by head, from [`note_owner`]). A writer
/// naming the uuid counts its owned shards, at least 1; a writer naming no
/// index counts its owned shards only. Never more than a writer's count,
/// nor than `shards`. The cap is per index: indices asked together can add
/// to more than a writer's count.
pub(super) fn of_index(
    writers: &[ShortWriter],
    uuid: &str,
    owned: &[usize],
    shards: usize,
) -> usize {
    let mut sum = 0usize;
    for (writer, &owned) in writers.iter().zip(owned) {
        let named = writer.uuids.iter().any(|u| u == uuid);
        if !named && !writer.uuids.is_empty() {
            continue;
        }
        let counted = if named { owned.max(1) } else { owned };
        sum = sum.saturating_add(counted.min(writer.shards));
    }
    sum.min(shards)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health_route::LiveMembers;

    fn lease(node: &str, short: Option<(u32, &[&str])>) -> NodeLease {
        let mut lease = NodeLease::new(node, &format!("e-{node}"), "a", i64::MAX);
        lease.copies_short = short.map(|(shards, uuids)| oss_format::CopiesShort {
            shards,
            uuids: uuids.iter().map(|u| (*u).to_owned()).collect(),
        });
        lease
    }

    /// `of_index` over shards whose heads name these owners.
    fn count(
        writers: &[ShortWriter],
        uuid: &str,
        owners: &[Option<(&str, Option<&str>)>],
    ) -> usize {
        let mut owned = vec![0; writers.len()];
        for (node, ephemeral) in owners.iter().flatten() {
            note_owner(writers, &mut owned, node, *ephemeral);
        }
        of_index(writers, uuid, &owned, owners.len())
    }

    // docs/specs/ebs-settings AC-13
    #[test]
    fn named_indices_count_their_owned_shards_and_at_least_one() {
        let leases = [
            lease("w1", Some((3, &["u1"]))),
            lease("w2", None),
            lease("w3", Some((0, &["u2"]))),
        ];
        let writers = writers(leases.iter());
        assert_eq!((writers.len(), total(&writers)), (1, 3));
        let w1 = Some(("w1", Some("e-w1")));
        let other = Some(("w2", Some("e-w2")));
        assert_eq!(count(&writers, "u1", &[w1, w1, other, None]), 2);
        assert_eq!(count(&writers, "u1", &[other, None]), 1, "named, no head");
        assert_eq!(count(&writers, "u2", &[w1, w1]), 0, "not named");
        let restarted = Some(("w1", Some("e-old")));
        assert_eq!(count(&writers, "u1", &[restarted, restarted]), 1);
        assert_eq!(
            count(&writers, "u1", &[w1, w1, w1, w1, w1]),
            3,
            "writer's count"
        );
    }

    // docs/specs/ebs-settings AC-13
    #[test]
    fn a_writer_naming_no_index_counts_the_shards_it_owns() {
        let leases = [lease("w1", Some((2, &[]))), lease("w2", Some((5, &["u9"])))];
        let writers = writers(leases.iter());
        let w1 = Some(("w1", None));
        let w2 = Some(("w2", Some("e-w2")));
        assert_eq!(total(&writers), 7);
        assert_eq!(count(&writers, "u1", &[w1, w2, None]), 1);
        assert_eq!(count(&writers, "u1", &[w2, None]), 0, "never every index");
        assert_eq!(count(&writers, "u9", &[w1, w2]), 2, "both");
        assert_eq!(count(&writers, "u9", &[w1]), 1, "the index's shards");
    }

    // docs/specs/ebs-settings AC-13
    #[test]
    fn expired_and_revoked_leases_name_nothing_short() {
        let mut revoked = lease("w1", Some((4, &["u1"])));
        revoked.revoked = true;
        let mut expired = lease("w2", Some((4, &["u1"])));
        expired.expires_at_millis = 1_000;
        let live = lease("w3", Some((1, &["u1"])));
        let observed = [revoked, expired, live];
        let members = LiveMembers {
            observed: &observed,
            local: None,
            now: Some(2_000),
        };
        let writers = writers(members.iter());
        assert_eq!(total(&writers), 1, "only the live writer");
    }
}
