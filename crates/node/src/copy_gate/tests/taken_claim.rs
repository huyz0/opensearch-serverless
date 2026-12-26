//! docs/specs/metadata-on-state AC-44 and AC-51, the gate's side: what a
//! take kept, at the taker's term, is never let go of as a retaken set,
//! and the take's claim is asked as one of every holder.

use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::{AT, Directory, linked, register, rig};
use crate::copy_gate::ShardGate;
use crate::copy_gate::tests::{LONG, entries, fleet};

/// Keeps commit `(term, generation)` through `gate` as the writer would.
fn publish_at(gate: &ShardGate, (term, generation): (u64, u64)) -> GateVerdict {
    let entries = entries(&["_0.cfs", "_1.cfs"]);
    gate.confirm(
        &GateCommit {
            term,
            generation,
            entries: &entries,
            source: Some(&Directory),
            claim: false,
        },
        LONG,
    )
}

// docs/specs/metadata-on-state AC-44
#[test]
fn a_retake_never_lets_go_of_the_set_a_take_kept_the_published_commit_at() {
    let (gates, keeper) = rig(fleet(), None);
    // The first publish after a take goes over the taken key's generation
    // at the taker's term: the taken set holds the published commit.
    let seed = gates.keep_taken(&AT, (&register(), 7), (3, None)).unwrap();
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(publish_at(&gate, (3, 7)), GateVerdict::Enough);
    assert!(keeper.dropped.lock().unwrap().is_empty(), "the seed went");
    // Taken again at term 4: the own set at 3 can never publish, and the
    // take at 4 kept the published commit apart.
    let seed = gates.keep_taken(&AT, (&register(), 7), (4, None)).unwrap();
    gates.seed_taken(&AT, seed);
    assert_eq!(publish_at(&gate, (4, 7)), GateVerdict::Enough);
    assert_eq!(*keeper.dropped.lock().unwrap(), [(3, 7)]);
    // An own set kept over the generation before the take is an earlier
    // writer's commit that never published: the take's own key, at 3,
    // holds the published commit, and only the earlier set goes.
    let (gates, keeper) = rig(fleet(), None);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(publish_at(&gate, (2, 7)), GateVerdict::Enough);
    let seed = gates.keep_taken(&AT, (&register(), 7), (3, None)).unwrap();
    gates.seed_taken(&AT, seed);
    assert_eq!(publish_at(&gate, (3, 7)), GateVerdict::Enough);
    assert_eq!(
        *keeper.dropped.lock().unwrap(),
        [(2, 7)],
        "the taken key stays"
    );
}

// docs/specs/metadata-on-state AC-51
#[test]
fn a_takes_claim_is_asked_as_a_claim_of_every_holder_and_the_next_commit_is_not() {
    let (gates, keeper, link) = linked(fleet(), None);
    let seed = gates.keep_taken(&AT, (&register(), 7), (3, None)).unwrap();
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    // The claim: the register's commit under the taker's term 3.
    let claimed = entries(&["_0.cfs", "_0.si"]);
    let claim = GateCommit {
        term: 3,
        generation: 7,
        entries: &claimed,
        source: Some(&Directory),
        claim: true,
    };
    assert_eq!(gate.confirm(&claim, LONG), GateVerdict::Enough);
    {
        let own = keeper.own.lock().unwrap();
        assert!(own[0].claim, "the writer's own copy");
        assert_eq!((own[0].base, own[0].files.len()), (Some((3, 7)), 0));
    }
    let sent = link.sent();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|(_, ask)| ask.claim && ask.term == 3));
    gate.swapped(&claim);
    // The first commit over the claim is an ordinary one, over 8.
    let next = entries(&["_0.cfs", "_0.si", "_1.cfs"]);
    let commit = GateCommit {
        term: 3,
        generation: 8,
        entries: &next,
        source: Some(&Directory),
        claim: false,
    };
    assert_eq!(gate.confirm(&commit, LONG), GateVerdict::Enough);
    assert!(!keeper.own.lock().unwrap()[1].claim);
    let after = link.sent();
    assert!(after[sent.len()..].iter().all(|(_, ask)| !ask.claim));
}
