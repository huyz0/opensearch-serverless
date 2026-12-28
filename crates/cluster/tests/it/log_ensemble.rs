//! The quorum log's ensemble register over the state store
//! (docs/specs/ebs-quorum-writer AC-2).

#![allow(clippy::disallowed_methods)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobError, BlobResult, ListPage, MemState, RegisterRead, StateStore, SwapOutcome};
use oss_cluster::log_ensemble::{EnsembleError, Ensembles};
use oss_format::{
    EnsembleFragment, EnsembleReplica, EnsembleState, MAX_ENSEMBLE_EPOCHS, decode_log_ensemble,
};

/// What the next write does instead of answering plainly.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    /// Applies, then answers an error.
    Lose,
    /// Answers an error without applying.
    Fail,
    /// Answers an error and keeps the write to apply later.
    Hold,
    /// Applies, then answers a conflict naming no generation, as a store
    /// retry after a lost answer does.
    AppliedConflict,
    /// Answers a conflict naming no generation without applying.
    BareConflict,
}

struct Faulty {
    inner: MemState,
    next: Mutex<Fault>,
    held: Mutex<Option<(String, u64, Vec<u8>)>>,
    creates: AtomicUsize,
    swaps: AtomicUsize,
    reads: AtomicUsize,
    fail_reads: Mutex<bool>,
    max_value: usize,
}

impl Faulty {
    fn new() -> Self {
        Self {
            inner: MemState::new(1 << 20),
            next: Mutex::new(Fault::None),
            held: Mutex::new(None),
            creates: AtomicUsize::new(0),
            swaps: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            fail_reads: Mutex::new(false),
            max_value: 1 << 20,
        }
    }

    fn arm(&self, fault: Fault) {
        *self.next.lock().unwrap() = fault;
    }

    /// Lands the write [`Fault::Hold`] kept, as a late request would.
    fn land_held(&self) -> SwapOutcome {
        let (key, expected, value) = self.held.lock().unwrap().take().unwrap();
        if expected == ABSENT_GENERATION {
            self.inner.create(&key, &value).unwrap()
        } else {
            self.inner.swap(&key, expected, &value).unwrap()
        }
    }

    fn written(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let fault = std::mem::replace(&mut *self.next.lock().unwrap(), Fault::None);
        match fault {
            Fault::Fail => return Err(BlobError::Unavailable),
            Fault::Hold => {
                *self.held.lock().unwrap() = Some((key.to_owned(), expected, value.to_vec()));
                return Err(BlobError::Unavailable);
            }
            Fault::BareConflict => return Ok(SwapOutcome::Conflict(None)),
            Fault::None | Fault::Lose | Fault::AppliedConflict => {}
        }
        let outcome = if expected == ABSENT_GENERATION {
            self.inner.create(key, value)?
        } else {
            self.inner.swap(key, expected, value)?
        };
        if fault == Fault::Lose {
            return Err(BlobError::Unavailable);
        }
        if fault == Fault::AppliedConflict {
            return Ok(SwapOutcome::Conflict(None));
        }
        Ok(outcome)
    }
}

impl StateStore for Faulty {
    fn max_value(&self) -> usize {
        self.max_value
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if *self.fail_reads.lock().unwrap() {
            return Err(BlobError::Unavailable);
        }
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.swaps.fetch_add(1, Ordering::Relaxed);
        if expected == ABSENT_GENERATION {
            panic!("an absent register is created, never swapped");
        }
        self.written(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.creates.fetch_add(1, Ordering::Relaxed);
        self.written(key, ABSENT_GENERATION, value)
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

fn fragment() -> EnsembleFragment {
    EnsembleFragment {
        first: 0,
        replicas: vec![
            EnsembleReplica {
                node_id: "w".to_owned(),
                incarnation: [1; 16],
            },
            EnsembleReplica {
                node_id: "p1".to_owned(),
                incarnation: [2; 16],
            },
            EnsembleReplica {
                node_id: "p2".to_owned(),
                incarnation: [3; 16],
            },
        ],
    }
}

fn stored(state: &Faulty) -> oss_format::LogEnsemble {
    let mut buf = vec![0u8; 1 << 16];
    let read = state
        .inner
        .read("t/cluster/log-ensembles/w", &mut buf)
        .unwrap()
        .unwrap();
    decode_log_ensemble(&buf[..read.len]).unwrap()
}

#[test]
fn the_first_open_creates_the_register_and_later_opens_raise_the_floor() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let empty = ensembles.read().unwrap();
    assert_eq!(empty.generation, ABSENT_GENERATION);
    assert!(empty.ensemble.epochs.is_empty());

    let one = ensembles.open(&empty, [9; 16], fragment()).unwrap();
    assert_eq!(state.creates.load(Ordering::Relaxed), 1);
    assert_eq!(state.swaps.load(Ordering::Relaxed), 0);
    assert_eq!(one.ensemble.floor, 1);
    let opened = one.opened_by(&[9; 16]).unwrap();
    assert_eq!((opened.epoch, opened.state), (1, EnsembleState::Open));
    assert_eq!(opened.fragments, vec![fragment()]);
    assert_eq!(stored(&state), one.ensemble);
    assert_eq!(ensembles.read().unwrap(), one);

    let two = ensembles.open(&one, [10; 16], fragment()).unwrap();
    assert_eq!(state.swaps.load(Ordering::Relaxed), 1);
    assert_eq!(two.ensemble.floor, 2);
    assert_eq!(two.opened_by(&[10; 16]).unwrap().epoch, 2);
    assert_eq!(two.ensemble.epochs.len(), 2, "the earlier epoch is kept");
    // A floor raised past every epoch (a seal) is opened above.
    let mut sealed = two.ensemble.clone();
    sealed.floor = 7;
    let raised = ensembles
        .open(
            &oss_cluster::log_ensemble::EnsembleRead {
                generation: two.generation,
                ensemble: sealed,
            },
            [11; 16],
            fragment(),
        )
        .unwrap();
    assert_eq!(raised.opened_by(&[11; 16]).unwrap().epoch, 8);
}

#[test]
fn a_conflict_answers_the_value_now_and_never_writes_over_it() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let empty = ensembles.read().unwrap();
    let mine = ensembles.open(&empty, [1; 16], fragment()).unwrap();
    // Another opener got there from the stale read: a create conflicts.
    let Err(EnsembleError::Conflict(now)) = ensembles.open(&empty, [2; 16], fragment()) else {
        panic!("a stale create must conflict");
    };
    assert_eq!(now, mine);
    let after = ensembles.open(&mine, [3; 16], fragment()).unwrap();
    let Err(EnsembleError::Conflict(now)) = ensembles.open(&mine, [4; 16], fragment()) else {
        panic!("a stale swap must conflict");
    };
    assert_eq!(now, after);
    assert!(now.opened_by(&[4; 16]).is_none());
    // A fresh open from the value answered lands.
    let fresh = ensembles.open(&now, [4; 16], fragment()).unwrap();
    assert_eq!(fresh.opened_by(&[4; 16]).unwrap().epoch, 3);
}

#[test]
fn an_ambiguous_error_reads_and_decides_by_the_nonce() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let empty = ensembles.read().unwrap();
    // Applied, answer lost: landed.
    state.arm(Fault::Lose);
    let landed = ensembles.open(&empty, [1; 16], fragment()).unwrap();
    assert_eq!(landed.opened_by(&[1; 16]).unwrap().epoch, 1);
    assert_eq!(stored(&state), landed.ensemble);
    // Not applied: not seen, with the value now.
    state.arm(Fault::Fail);
    let Err(EnsembleError::NotSeen(now)) = ensembles.open(&landed, [2; 16], fragment()) else {
        panic!("a failed write is not seen");
    };
    assert_eq!(now, landed);
    // Another opener's epoch is not mistaken for this one's.
    let other = ensembles.open(&now, [3; 16], fragment()).unwrap();
    state.arm(Fault::Fail);
    let Err(EnsembleError::Conflict(now)) = ensembles.open(&landed, [6; 16], fragment()) else {
        panic!("a write from a moved register can never land: a conflict");
    };
    assert_eq!(now, other);
    assert!(now.opened_by(&[6; 16]).is_none());
    // The failure and the read after it: the store's error.
    state.arm(Fault::Fail);
    *state.fail_reads.lock().unwrap() = true;
    assert!(matches!(
        ensembles.open(&other, [5; 16], fragment()),
        Err(EnsembleError::Store(_))
    ));
    *state.fail_reads.lock().unwrap() = false;
}

#[test]
fn a_late_landing_shows_by_its_nonce_and_can_be_closed_empty() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let one = ensembles
        .open(&ensembles.read().unwrap(), [1; 16], fragment())
        .unwrap();
    state.arm(Fault::Hold);
    let Err(EnsembleError::NotSeen(now)) = ensembles.open(&one, [2; 16], fragment()) else {
        panic!("held write is not seen");
    };
    assert!(now.opened_by(&[2; 16]).is_none());
    assert!(matches!(state.land_held(), SwapOutcome::Applied(_)));
    let late = ensembles.read().unwrap();
    let epoch = late.opened_by(&[2; 16]).unwrap().epoch;
    assert_eq!(epoch, 2);
    let closed = ensembles.close(&late, epoch, &[2; 16], None).unwrap();
    assert_eq!(
        closed.epoch(epoch).unwrap().state,
        EnsembleState::Closed(None)
    );
    assert_eq!(stored(&state), closed.ensemble);
    // Again at the same entry: no write.
    let swaps = state.swaps.load(Ordering::Relaxed);
    assert_eq!(
        ensembles.close(&closed, epoch, &[2; 16], None).unwrap(),
        closed
    );
    assert_eq!(state.swaps.load(Ordering::Relaxed), swaps);
    // At another entry, or an epoch not kept: refused.
    assert!(matches!(
        ensembles.close(&closed, epoch, &[2; 16], Some(4)),
        Err(EnsembleError::NoSuchEpoch)
    ));
    assert!(matches!(
        ensembles.close(&closed, 99, &[2; 16], None),
        Err(EnsembleError::NoSuchEpoch)
    ));
    // Another attempt's epoch at that number is not this one's to close.
    assert!(matches!(
        ensembles.close(&closed, 1, &[2; 16], None),
        Err(EnsembleError::NoSuchEpoch)
    ));
    // A close whose answer is lost is decided by the state read.
    state.arm(Fault::Lose);
    let shut = ensembles.close(&closed, 1, &[1; 16], Some(17)).unwrap();
    assert_eq!(
        shut.epoch(1).unwrap().state,
        EnsembleState::Closed(Some(17))
    );
}

#[test]
fn a_full_register_refuses_an_open_without_writing() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let mut read = ensembles.read().unwrap();
    for n in 0..MAX_ENSEMBLE_EPOCHS {
        read = ensembles.open(&read, [n as u8; 16], fragment()).unwrap();
    }
    let writes = state.swaps.load(Ordering::Relaxed);
    assert!(matches!(
        ensembles.open(&read, [200; 16], fragment()),
        Err(EnsembleError::Full)
    ));
    assert_eq!(state.swaps.load(Ordering::Relaxed), writes);
    // A fragment with a bad node id is a format refusal, not room.
    let fresh = Faulty::new();
    let ensembles = Ensembles::new(&fresh, "t/", "w").unwrap();
    let mut bad = fragment();
    bad.replicas[1].node_id = "a b".to_owned();
    assert!(matches!(
        ensembles.open(&ensembles.read().unwrap(), [1; 16], bad),
        Err(EnsembleError::Corrupt(_))
    ));
    assert_eq!(fresh.creates.load(Ordering::Relaxed), 0);
    assert!(Ensembles::new(&fresh, "t", "w").is_err());
}

#[test]
fn a_value_past_its_byte_bound_is_room_not_a_bad_value() {
    use oss_cluster::log_ensemble::EnsembleRead;
    use oss_format::{EnsembleEpoch, LogEnsemble, encode_log_ensemble};
    let long = |n: u8| EnsembleReplica {
        node_id: format!("{}{n}", "n".repeat(120)),
        incarnation: [n; 16],
    };
    let wide = |first: u64| EnsembleFragment {
        first,
        replicas: vec![long(1), long(2), long(3)],
    };
    // Fill the register with long fragments up to just under its bound.
    let mut ensemble = LogEnsemble::default();
    'fill: for e in 1..=40u64 {
        ensemble.floor = e;
        ensemble.epochs.push(EnsembleEpoch {
            epoch: e,
            opener: [e as u8; 16],
            state: EnsembleState::Closed(None),
            fragments: Vec::new(),
        });
        for f in 0..8 {
            ensemble.epochs.last_mut().unwrap().fragments.push(wide(f));
            if encode_log_ensemble(&ensemble).is_err() {
                ensemble.epochs.last_mut().unwrap().fragments.pop();
                break 'fill;
            }
        }
    }
    assert!(ensemble.epochs.len() < MAX_ENSEMBLE_EPOCHS);
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let from = EnsembleRead {
        generation: 5,
        ensemble,
    };
    assert!(matches!(
        ensembles.open(&from, [200; 16], wide(0)),
        Err(EnsembleError::Full)
    ));
    assert_eq!(state.swaps.load(Ordering::Relaxed), 0);
}

#[test]
fn a_backend_holding_less_than_the_bound_is_room_too() {
    let state = Faulty {
        max_value: 120,
        ..Faulty::new()
    };
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    assert!(matches!(
        ensembles.open(&ensembles.read().unwrap(), [1; 16], fragment()),
        Err(EnsembleError::Full)
    ));
    assert_eq!(state.creates.load(Ordering::Relaxed), 0);
}

#[test]
fn a_conflict_naming_no_generation_is_decided_by_the_nonce() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let one = ensembles
        .open(&ensembles.read().unwrap(), [1; 16], fragment())
        .unwrap();
    // The store's retry found its own first write: landed.
    state.arm(Fault::AppliedConflict);
    let two = ensembles.open(&one, [2; 16], fragment()).unwrap();
    assert_eq!(two.opened_by(&[2; 16]).unwrap().epoch, 2);
    assert_eq!(stored(&state), two.ensemble);
    // Refused with nothing applied, register unmoved: it may still land.
    state.arm(Fault::BareConflict);
    let Err(EnsembleError::NotSeen(now)) = ensembles.open(&two, [3; 16], fragment()) else {
        panic!("an unmoved register after a bare conflict is not seen");
    };
    assert_eq!(now, two);
    // A close answered the same way is decided by its state.
    state.arm(Fault::AppliedConflict);
    let shut = ensembles.close(&two, 2, &[2; 16], Some(3)).unwrap();
    assert_eq!(shut.epoch(2).unwrap().state, EnsembleState::Closed(Some(3)));
}

#[test]
fn a_nonce_opens_once_and_the_last_epoch_number_is_never_passed() {
    use oss_cluster::log_ensemble::EnsembleRead;
    use oss_format::MAX_ENSEMBLE_NUMBER;
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let one = ensembles
        .open(&ensembles.read().unwrap(), [1; 16], fragment())
        .unwrap();
    assert!(matches!(
        ensembles.open(&one, [1; 16], fragment()),
        Err(EnsembleError::ReusedNonce)
    ));
    let mut top = one.ensemble.clone();
    top.floor = MAX_ENSEMBLE_NUMBER;
    let swaps = state.swaps.load(Ordering::Relaxed);
    assert!(matches!(
        ensembles.open(
            &EnsembleRead {
                generation: one.generation,
                ensemble: top,
            },
            [2; 16],
            fragment()
        ),
        Err(EnsembleError::Exhausted)
    ));
    assert_eq!(state.swaps.load(Ordering::Relaxed), swaps);
}

#[test]
fn a_close_that_failed_or_started_stale_never_reports_closed() {
    let state = Faulty::new();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    let one = ensembles
        .open(&ensembles.read().unwrap(), [1; 16], fragment())
        .unwrap();
    state.arm(Fault::Fail);
    let Err(EnsembleError::NotSeen(now)) = ensembles.close(&one, 1, &[1; 16], Some(4)) else {
        panic!("a failed close is not seen");
    };
    assert_eq!(now.epoch(1).unwrap().state, EnsembleState::Open);
    let two = ensembles.open(&now, [2; 16], fragment()).unwrap();
    let Err(EnsembleError::Conflict(now)) = ensembles.close(&one, 1, &[1; 16], Some(4)) else {
        panic!("a close from a stale read conflicts");
    };
    assert_eq!(now, two);
    assert_eq!(stored(&state), two.ensemble);
}

#[test]
fn a_stored_value_past_the_read_buffer_is_corrupt_not_transient() {
    let state = Faulty {
        max_value: 120,
        ..Faulty::new()
    };
    let long = format!("log-ensemble 1\nfloor 0\n{}", "x".repeat(200));
    state
        .inner
        .create("t/cluster/log-ensembles/w", long.as_bytes())
        .unwrap();
    let ensembles = Ensembles::new(&state, "t/", "w").unwrap();
    assert!(matches!(ensembles.read(), Err(EnsembleError::Corrupt(_))));
}
