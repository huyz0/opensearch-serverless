//! Forgetting epochs in the ensemble register
//! (docs/specs/ebs-quorum-upkeep U1): only closed epochs of the opener
//! named, never the highest, in an open's write or on their own.

use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::{BlobError, BlobResult, ListPage, MemState, RegisterRead, StateStore, SwapOutcome};
use oss_cluster::log_ensemble::{EnsembleError, EnsembleRead, Ensembles};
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

/// Epochs 1 to `n`, opened by nonces `[k; 16]` for epoch k + 1.
fn opened(ensembles: &Ensembles<'_>, n: usize) -> EnsembleRead {
    let mut read = ensembles.read().unwrap();
    for k in 0..n {
        read = ensembles.open(&read, [k as u8; 16], fragment()).unwrap();
    }
    read
}

fn numbers(read: &EnsembleRead) -> Vec<u64> {
    read.ensemble.epochs.iter().map(|e| e.epoch).collect()
}

#[test]
fn only_closed_epochs_of_the_opener_named_go_and_never_the_highest() {
    let state = MemState::new(1 << 20);
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = opened(&ensembles, 4);
    read = ensembles.close(&read, 1, &[0; 16], Some(3)).unwrap();
    read = ensembles.close(&read, 2, &[1; 16], None).unwrap();
    read = ensembles.close(&read, 4, &[3; 16], Some(1)).unwrap();
    let forget = [
        (1, [0; 16]), // closed, its opener: goes
        (2, [9; 16]), // another opener: stays
        (3, [2; 16]), // open: stays
        (4, [3; 16]), // the highest: stays
        (7, [6; 16]), // not kept: nothing
    ];
    let after = ensembles.forget(&read, &forget).unwrap();
    assert_eq!(numbers(&after), vec![2, 3, 4]);
    assert_eq!(after.ensemble.floor, 4);
    assert_eq!(ensembles.read().unwrap(), after);
    // Nothing left to drop: no write.
    let again = ensembles.forget(&after, &forget).unwrap();
    assert_eq!(again.generation, after.generation);
}

#[test]
fn an_open_drops_the_closed_epochs_named_in_its_one_write_even_at_the_bound() {
    let state = MemState::new(1 << 20);
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = opened(&ensembles, MAX_ENSEMBLE_EPOCHS);
    for k in 0..MAX_ENSEMBLE_EPOCHS {
        read = ensembles
            .close(&read, k as u64 + 1, &[k as u8; 16], Some(0))
            .unwrap();
    }
    assert!(matches!(
        ensembles.open(&read, [200; 16], fragment()),
        Err(EnsembleError::Full)
    ));
    let forget = [(1, [0; 16]), (64, [63; 16])];
    let after = ensembles
        .open_forgetting(&read, [200; 16], fragment(), &forget)
        .unwrap();
    assert_eq!(after.generation, read.generation + 1);
    assert!(after.epoch(1).is_none());
    assert!(after.epoch(64).is_none(), "below the opened epoch: may go");
    let new = after.opened_by(&[200; 16]).unwrap();
    assert_eq!((new.epoch, new.state), (65, EnsembleState::Open));
    assert_eq!(after.ensemble.epochs.len(), MAX_ENSEMBLE_EPOCHS - 1);
}

#[test]
fn a_forget_on_a_moved_register_conflicts_and_writes_nothing() {
    let state = MemState::new(1 << 20);
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = opened(&ensembles, 2);
    read = ensembles.close(&read, 1, &[0; 16], None).unwrap();
    let moved = ensembles.close(&read, 2, &[1; 16], None).unwrap();
    let Err(EnsembleError::Conflict(now)) = ensembles.forget(&read, &[(1, [0; 16])]) else {
        panic!("a stale read conflicts");
    };
    assert_eq!(now, moved);
    assert_eq!(numbers(&ensembles.read().unwrap()), vec![1, 2]);
}

/// A store whose next swap lands and then answers an error.
struct LostAnswer {
    inner: MemState,
    lose: AtomicBool,
}

impl StateStore for LostAnswer {
    fn max_value(&self) -> usize {
        self.inner.max_value()
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let done = self.inner.swap(key, expected, value)?;
        if self.lose.swap(false, Ordering::Relaxed) {
            return Err(BlobError::Unavailable);
        }
        Ok(done)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: passes the test store's listing through; nothing here calls it.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

#[test]
fn a_lost_answer_is_decided_by_whether_the_epochs_are_gone() {
    let state = LostAnswer {
        inner: MemState::new(1 << 20),
        lose: AtomicBool::new(false),
    };
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = opened(&ensembles, 2);
    read = ensembles.close(&read, 1, &[0; 16], None).unwrap();
    state.lose.store(true, Ordering::Relaxed);
    let after = ensembles.forget(&read, &[(1, [0; 16])]).unwrap();
    assert_eq!(numbers(&after), vec![2]);
}

#[test]
fn a_lost_answer_lands_when_all_but_the_highest_named_are_gone() {
    let state = LostAnswer {
        inner: MemState::new(1 << 20),
        lose: AtomicBool::new(false),
    };
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = opened(&ensembles, 2);
    read = ensembles.close(&read, 1, &[0; 16], None).unwrap();
    read = ensembles.close(&read, 2, &[1; 16], None).unwrap();
    state.lose.store(true, Ordering::Relaxed);
    // Epoch 2 is the highest: it stays, and its staying is no failure.
    let after = ensembles
        .forget(&read, &[(1, [0; 16]), (2, [1; 16])])
        .unwrap();
    assert_eq!(numbers(&after), vec![2]);
}
