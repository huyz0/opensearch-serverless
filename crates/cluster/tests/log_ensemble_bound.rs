//! The ensemble register at its epoch bound
//! (docs/specs/ebs-quorum-takeover D5, AC-18): epochs closed empty make
//! room for an open, nothing else does.

use oss_blob::MemState;
use oss_cluster::log_ensemble::{EnsembleError, Ensembles};
use oss_format::{EnsembleFragment, EnsembleReplica, EnsembleState, MAX_ENSEMBLE_EPOCHS};

fn fragment() -> EnsembleFragment {
    EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "w".into(),
            incarnation: [7; 16],
        }],
    }
}

#[test]
fn a_register_at_its_epoch_bound_drops_epochs_closed_empty_to_open() {
    let state = MemState::new(1 << 20);
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = ensembles.read().unwrap();
    for n in 0..MAX_ENSEMBLE_EPOCHS {
        read = ensembles.open(&read, [n as u8; 16], fragment()).unwrap();
    }
    // Epoch 3 closed empty, epoch 4 closed with entries.
    read = ensembles.close(&read, 3, &[2; 16], None).unwrap();
    read = ensembles.close(&read, 4, &[3; 16], Some(9)).unwrap();
    let opened = ensembles.open(&read, [200; 16], fragment()).unwrap();
    let next = opened.opened_by(&[200; 16]).unwrap().epoch;
    assert_eq!(
        next,
        MAX_ENSEMBLE_EPOCHS as u64 + 1,
        "the floor never goes back"
    );
    assert!(opened.epoch(3).is_none(), "closed empty: dropped");
    assert_eq!(
        opened.epoch(4).unwrap().state,
        EnsembleState::Closed(Some(9))
    );
    assert_eq!(opened.ensemble.epochs.len(), MAX_ENSEMBLE_EPOCHS);
    assert_eq!(ensembles.read().unwrap().ensemble, opened.ensemble);
    // Only epochs closed empty go: with none left, the register is full.
    assert!(matches!(
        ensembles.open(&opened, [201; 16], fragment()),
        Err(EnsembleError::Full)
    ));
}
