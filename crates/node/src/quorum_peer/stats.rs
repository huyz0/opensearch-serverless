//! The `serverless_quorum_log` stats section with the writer's counters
//! under `writer` (docs/specs/ebs-quorum-writer).

use std::fmt::Write as _;

use oss_writer::log::quorum::QuorumStats;

/// What the writer's log holds for shards that have not published, and
/// the writes it refused for it (docs/specs/ebs-accept, EA-vi design L).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unpublished {
    /// The bytes held at or above the epochs' trim points, at the last
    /// upkeep.
    pub held_bytes: u64,
    /// Groups refused for one shard past the age bound.
    pub refused_shard: u64,
    /// Groups refused by the node's byte backstop.
    pub refused_node: u64,
    /// The publishes after rolls past a failing peer.
    pub after_roll: AfterRoll,
}

/// The publishes a writer made after rolling its quorum epoch past a
/// failing peer (docs/specs/ebs-quorum-roll R-d).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AfterRoll {
    /// Shards noted for a publish, one count a shard a roll.
    pub forced: u64,
    /// Of those, done: published by this step, found published by another
    /// pass, or gone or released.
    pub published: u64,
    /// Publish attempts that failed; each is tried again at the next pass.
    pub failed: u64,
    /// Shards still waiting for their publish.
    pub waiting: u64,
}

/// The section from the replica's object, when the node runs one, and the
/// writer's counters, when it writes the quorum log: `None` with neither.
#[must_use]
pub fn section(
    replica: Option<String>,
    writer: Option<(QuorumStats, Unpublished)>,
) -> Option<String> {
    let Some((w, u)) = writer else {
        return replica;
    };
    // ALLOC: one short JSON object, per stats call.
    let mut out = String::with_capacity(512);
    let _ = write!(
        out,
        "\"writer\":{{\"epochs_opened\":{},\"refused\":{{\"not_ready\":{},\"previous\":{},\"zones\":{},\"register\":{},\"terminal\":{}}},\"landed\":{},\"unknown\":{},\"ended\":{},\"closed\":{},\"epochs_held\":{},\"forgotten\":{},\"rolled\":{},\"roll_skipped\":{{\"no_set\":{},\"bound\":{}}},\"rolled_held\":{},\"rolled_idle\":{},\"rolled_reopen\":{},\"closed_own_forced\":{},\"degraded\":{{\"opens\":{},\"rolls\":{},\"returns\":{},\"last_open\":{}}},\"unpublished\":{{\"held_bytes\":{},\"refused_shard\":{},\"refused_node\":{},\"after_roll\":{{\"forced\":{},\"published\":{},\"failed\":{},\"waiting\":{}}}}},\"resent\":{},\"peers_lost\":{},\"peers_skipped\":{},\"acks\":{{\"one\":{},\"two\":{}}},\"terminal\":{}}}",
        w.epochs_opened,
        w.refused_not_ready,
        w.refused_previous,
        w.refused_zones,
        w.refused_register,
        w.refused_terminal,
        w.landed,
        w.unknown,
        w.ended,
        w.closed,
        w.epochs_held,
        w.forgotten,
        w.rolled,
        w.roll_skipped_no_set,
        w.roll_skipped_bound,
        w.rolled_held,
        w.rolled_idle,
        w.rolled_reopen,
        w.closed_own_forced,
        w.degraded_opens,
        w.degraded_rolls,
        w.degraded_returns,
        w.degraded,
        u.held_bytes,
        u.refused_shard,
        u.refused_node,
        u.after_roll.forced,
        u.after_roll.published,
        u.after_roll.failed,
        u.after_roll.waiting,
        w.resent,
        w.peers_lost,
        w.peers_skipped,
        w.acks_one,
        w.acks_two,
        w.terminal
    );
    Some(match replica {
        // The replica's object, with the writer's member last.
        Some(mut r) if r.ends_with('}') => {
            r.pop();
            let _ = write!(r, ",{out}}}");
            r
        }
        _ => format!("{{{out}}}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_writer_joins_the_replicas_object_or_stands_alone() {
        assert_eq!(section(None, None), None);
        assert_eq!(
            section(Some("{\"state\":\"open\"}".into()), None).as_deref(),
            Some("{\"state\":\"open\"}")
        );
        let stats = QuorumStats {
            epochs_opened: 1,
            landed: 4,
            forgotten: 2,
            rolled: 5,
            roll_skipped_bound: 6,
            acks_two: 3,
            ..QuorumStats::default()
        };
        let unpublished = Unpublished {
            held_bytes: 7,
            refused_shard: 8,
            refused_node: 9,
            after_roll: AfterRoll {
                forced: 1,
                published: 2,
                failed: 3,
                waiting: 4,
            },
        };
        let joined = section(
            Some("{\"state\":\"open\"}".into()),
            Some((stats, unpublished)),
        )
        .expect("a section");
        assert!(
            joined.contains(
                "\"unpublished\":{\"held_bytes\":7,\"refused_shard\":8,\"refused_node\":9,\"after_roll\":{\"forced\":1,\"published\":2,\"failed\":3,\"waiting\":4}}"
            ),
            "{joined}"
        );
        assert!(
            joined.starts_with("{\"state\":\"open\",\"writer\":{\"epochs_opened\":1,"),
            "{joined}"
        );
        assert!(
            joined.contains("\"landed\":4,")
                && joined.contains("\"forgotten\":2,")
                && joined.contains("\"rolled\":5,\"roll_skipped\":{\"no_set\":0,\"bound\":6},")
                && joined.contains("\"two\":3}"),
            "{joined}"
        );
        let alone = section(None, Some((stats, Unpublished::default()))).expect("a section");
        assert!(
            alone.starts_with("{\"writer\":{") && alone.ends_with("}}"),
            "{alone}"
        );
    }
}
