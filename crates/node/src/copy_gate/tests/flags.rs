//! docs/specs/ebs-recopy-time AC-2 and AC-3, the asker's side: each ask
//! carries the time its asker still waits, a drain's or a repair's ask
//! the bulk mark, and a holder that cannot read them is asked again
//! without them, once, and remembered.

use std::time::Duration;

use oss_cluster::copies::WriterCopy;

use super::*;

/// A link whose holders `older` refuse any request carrying the deadline
/// or the bulk mark, as an older process does; the rest confirm.
fn refusing_flags(older: &'static [&'static str]) -> Arc<Scripted> {
    Scripted::new(Box::new(move |lease, request| {
        let flagged = request.deadline_millis.is_some() || request.bulk;
        if flagged && older.contains(&lease.node_id.as_str()) {
            return Err(LinkError::Malformed);
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }))
}

fn kept(gate: &ShardGate, generation: u64) -> GateVerdict {
    let files: Arc<[CopyFile]> = vec![file("_0.cfs")].into();
    gate.keep(
        WriterCopy::Regional,
        (3, generation),
        &files,
        Duration::from_secs(5),
    )
}

#[test]
fn a_publish_ask_carries_the_time_left_and_only_a_drains_or_repairs_ask_is_bulk() {
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert_eq!(kept(&gate, 11), GateVerdict::Enough);
    let sent = link.sent();
    let (publish, bulk) = sent.split_at(1);
    let most = u64::try_from(LONG.as_millis()).expect("millis");
    for (_, request) in &sent {
        let left = request.deadline_millis.expect("a deadline");
        assert!(left > 0 && left <= most, "{left} of {most}");
    }
    assert!(!publish[0].1.bulk, "a publish's ask is not bulk");
    // The time left, not the timeout: keep() was given 5 s of its 10.
    for (_, request) in bulk {
        assert!(request.deadline_millis.is_some_and(|left| left <= 5_000));
    }
    assert!(
        !bulk.is_empty() && bulk.iter().all(|(_, r)| r.bulk),
        "{bulk:?}"
    );
}

#[test]
fn an_older_holder_is_asked_again_without_the_flags_once_and_then_never_sent_them() {
    // Every holder is older, so whichever the gate asks refuses the flags.
    let link = refusing_flags(&["a1", "b1", "b2", "c1"]);
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    let first = link.sent();
    assert_eq!(first.len(), 2, "asked twice: {first:?}");
    assert_eq!(first[0].0, first[1].0, "the same holder");
    assert!(first[0].1.deadline_millis.is_some());
    assert_eq!(first[1].1.deadline_millis, None);
    assert!(!first[1].1.bulk);
    assert_eq!(gates.stats().older_asks.load(Ordering::Relaxed), 1);
    // Remembered: the drain's or repair's next ask to it goes plain at once
    // and finishes.
    assert_eq!(kept(&gate, 11), GateVerdict::Enough);
    let again: Vec<_> = link.sent().split_off(2);
    let to_first: Vec<_> = again.iter().filter(|(n, _)| *n == first[0].0).collect();
    assert!(!to_first.is_empty(), "{again:?}");
    assert!(
        to_first
            .iter()
            .all(|(_, r)| r.deadline_millis.is_none() && !r.bulk),
        "{to_first:?}"
    );
}

#[test]
fn a_lost_call_is_not_taken_for_an_older_holder() {
    let link = Scripted::new(Box::new(|_, _| Err(LinkError::Lost)));
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Short);
    assert_eq!(gates.stats().older_asks.load(Ordering::Relaxed), 0);
    assert!(link.sent().iter().all(|(_, r)| r.deadline_millis.is_some()));
}
