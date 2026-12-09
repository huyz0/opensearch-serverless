//! The `serverless_quorum_log` stats section with the writer's counters
//! under `writer` (docs/specs/ebs-quorum-writer).

use std::fmt::Write as _;

use oss_writer::log::quorum::QuorumStats;

/// The section from the replica's object, when the node runs one, and the
/// writer's counters, when it writes the quorum log: `None` with neither.
#[must_use]
pub fn section(replica: Option<String>, writer: Option<QuorumStats>) -> Option<String> {
    let Some(w) = writer else {
        return replica;
    };
    // ALLOC: one short JSON object, per stats call.
    let mut out = String::with_capacity(512);
    let _ = write!(
        out,
        "\"writer\":{{\"epochs_opened\":{},\"refused\":{{\"not_ready\":{},\"previous\":{},\"zones\":{},\"register\":{},\"terminal\":{}}},\"landed\":{},\"unknown\":{},\"ended\":{},\"closed\":{},\"epochs_held\":{},\"forgotten\":{},\"rolled\":{},\"roll_skipped\":{{\"no_set\":{},\"bound\":{}}},\"resent\":{},\"peers_lost\":{},\"peers_skipped\":{},\"acks\":{{\"one\":{},\"two\":{}}},\"terminal\":{}}}",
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
        let joined = section(Some("{\"state\":\"open\"}".into()), Some(stats)).expect("a section");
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
        let alone = section(None, Some(stats)).expect("a section");
        assert!(
            alone.starts_with("{\"writer\":{") && alone.ends_with("}}"),
            "{alone}"
        );
    }
}
