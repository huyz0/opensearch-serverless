//! docs/specs/ebs-drain-quorum AC-3: the epochs a draining node keeps for
//! other writers, read from a real replica and scripted registers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oss_format::{EnsembleEpoch, EnsembleFragment, EnsembleReplica, EnsembleState, LogEnsemble};
use oss_quorum_log::{FsDisk, QuorumReplica, Run};
use oss_testkit::TempDir;

use super::{QuorumHeld, ReplicaEpochs};
use crate::quorum_replica::ReplicaSlot;

/// Appends one entry of `writer`'s `epoch` to `replica`.
fn append(replica: &QuorumReplica, writer: &str, epoch: u64) {
    let frames: [&[u8]; 1] = [b"entry"];
    let answer = replica.append_run(&Run {
        writer,
        epoch,
        incarnation: replica.incarnation(),
        start: 0,
        first: 0,
        lac: None,
        trim: 0,
        frames: &frames,
    });
    assert_eq!(answer.through, Some(0), "{:?}", answer.refusal);
}

fn epoch(n: u64, state: EnsembleState, replicas: &[&str]) -> EnsembleEpoch {
    EnsembleEpoch {
        epoch: n,
        opener: [0; 16],
        state,
        fragments: vec![EnsembleFragment {
            first: 0,
            replicas: replicas
                .iter()
                .map(|node| EnsembleReplica {
                    node_id: (*node).to_owned(),
                    incarnation: [0; 16],
                })
                .collect(),
        }],
    }
}

type Registers = Arc<Mutex<HashMap<String, Result<Option<LogEnsemble>, String>>>>;

fn registers_of(registers: &Registers) -> super::ReadEnsemble {
    let registers = Arc::clone(registers);
    Box::new(move |writer| {
        registers
            .lock()
            .unwrap()
            .get(writer)
            .cloned()
            .unwrap_or(Ok(None))
    })
}

fn set(registers: &Registers, writer: &str, value: Result<Option<LogEnsemble>, String>) {
    registers.lock().unwrap().insert(writer.to_owned(), value);
}

fn ensemble(epochs: Vec<EnsembleEpoch>) -> Result<Option<LogEnsemble>, String> {
    Ok(Some(LogEnsemble { floor: 0, epochs }))
}

// docs/specs/ebs-drain-quorum AC-3
#[test]
fn only_other_writers_open_epochs_naming_this_node_keep_the_drain() {
    let dir = TempDir::new("drain-quorum");
    let replica = Arc::new(
        QuorumReplica::open(Box::new(FsDisk::new(dir.path().join("r")).unwrap())).unwrap(),
    );
    append(&replica, "x", 1);
    append(&replica, "y", 4);
    // Its own writer's epoch: handed over by the writer's own hand-over.
    append(&replica, "d", 2);
    let slot = ReplicaSlot::serving(Arc::clone(&replica));
    let registers: Registers = Arc::default();
    let epochs = ReplicaEpochs::new(Arc::clone(&slot), registers_of(&registers), "d");
    set(
        &registers,
        "x",
        ensemble(vec![epoch(1, EnsembleState::Open, &["x", "d", "c1"])]),
    );
    set(
        &registers,
        "y",
        ensemble(vec![epoch(4, EnsembleState::Open, &["y", "d", "c1"])]),
    );
    set(
        &registers,
        "d",
        ensemble(vec![epoch(2, EnsembleState::Open, &["d", "b1", "c1"])]),
    );
    assert_eq!(epochs.open_foreign(), 2);
    // x rolled off this node: its epoch 1 closed, a new one elsewhere.
    set(
        &registers,
        "x",
        ensemble(vec![
            epoch(1, EnsembleState::Closed(Some(0)), &["x", "d", "c1"]),
            epoch(2, EnsembleState::Open, &["x", "b1", "c1"]),
        ]),
    );
    assert_eq!(epochs.open_foreign(), 1);
    // A register that cannot be read keeps every epoch of its writer.
    set(&registers, "y", Err("store down".to_owned()));
    assert_eq!(epochs.open_foreign(), 1);
    // An open epoch whose fragments no longer name this node does not.
    set(
        &registers,
        "y",
        ensemble(vec![epoch(4, EnsembleState::Open, &["y", "b1", "c1"])]),
    );
    assert_eq!(epochs.open_foreign(), 0);
    // An absent register lists nothing open.
    set(
        &registers,
        "x",
        ensemble(vec![epoch(1, EnsembleState::Open, &["x", "d", "c1"])]),
    );
    assert_eq!(epochs.open_foreign(), 1);
    registers.lock().unwrap().remove("x");
    assert_eq!(epochs.open_foreign(), 0);
    assert!(!slot.leaving());
    epochs.leave();
    assert!(slot.leaving());
}

// docs/specs/ebs-drain-quorum AC-3
#[test]
fn a_node_with_no_open_replica_keeps_nothing_and_a_replaying_one_waits() {
    let epochs = ReplicaEpochs::new(ReplicaSlot::off(), Box::new(|_| Ok(None)), "d");
    assert_eq!(epochs.open_foreign(), 0);
    let epochs = ReplicaEpochs::new(ReplicaSlot::opening(), Box::new(|_| Ok(None)), "d");
    assert_eq!(epochs.open_foreign(), 1, "its journal may hold open epochs");
}
