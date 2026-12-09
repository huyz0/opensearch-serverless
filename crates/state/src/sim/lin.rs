//! A linearizability checker for register histories: Wing and Gong's
//! search with Lowe's memo, per key (a register's history is independent
//! of every other key's).

use std::collections::HashSet;

use oss_blob::register::{ABSENT_GENERATION, SwapOutcome, bump_generation};

/// What a client asked of one register.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// Create if absent, first generation drawn from `rand`.
    Create {
        /// The value.
        value: Vec<u8>,
        /// The draw the leader will use.
        rand: u64,
    },
    /// Swap on `expected`.
    Swap {
        /// The generation read.
        expected: u64,
        /// The new value.
        value: Vec<u8>,
        /// The draw, used from absent.
        rand: u64,
    },
    /// Delete on `expected`.
    Delete {
        /// The generation read.
        expected: u64,
    },
    /// Read.
    Get,
}

/// What the client was told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Res {
    /// A create or swap's outcome.
    Swap(SwapOutcome),
    /// A delete's.
    Deleted(bool),
    /// A read's.
    Value(Option<(u64, Vec<u8>)>),
}

/// One client operation on one key.
#[derive(Clone, Debug)]
pub struct HistOp {
    /// When the client sent it.
    pub invoke: u64,
    /// When it was answered; `None` for a write whose fate is unknown, which
    /// may take effect at any later time or never.
    pub ret: Option<u64>,
    /// The request.
    pub call: Call,
    /// The answer, when there was one.
    pub res: Option<Res>,
}

type State = Option<(u64, Vec<u8>)>;

fn model(state: &State, call: &Call) -> (State, Res) {
    let held = state.as_ref().map_or(ABSENT_GENERATION, |(g, _)| *g);
    match call {
        Call::Create { value, rand } => match state {
            Some((g, _)) => (state.clone(), Res::Swap(SwapOutcome::Conflict(Some(*g)))),
            None => {
                let g = bump_generation(ABSENT_GENERATION, *rand).unwrap_or(ABSENT_GENERATION);
                (Some((g, value.clone())), Res::Swap(SwapOutcome::Applied(g)))
            }
        },
        Call::Swap {
            expected,
            value,
            rand,
        } => {
            if held != *expected {
                return (state.clone(), Res::Swap(SwapOutcome::Conflict(Some(held))));
            }
            match bump_generation(*expected, *rand) {
                Ok(g) => (Some((g, value.clone())), Res::Swap(SwapOutcome::Applied(g))),
                Err(_) => (state.clone(), Res::Swap(SwapOutcome::Conflict(Some(held)))),
            }
        }
        Call::Delete { expected } => {
            if state.is_some() && held == *expected {
                (None, Res::Deleted(true))
            } else {
                (state.clone(), Res::Deleted(false))
            }
        }
        Call::Get => (state.clone(), Res::Value(state.clone())),
    }
}

/// The history of one key that no order explains.
#[derive(Debug)]
pub struct NotLinearizable {
    /// The key.
    pub key: String,
    /// Its operations, for the report.
    pub ops: Vec<HistOp>,
}

/// The most operations on one key the search takes.
pub const MAX_OPS: usize = 128;

/// Whether `ops`, the history of one register, is linearizable.
///
/// # Panics
///
/// With more than [`MAX_OPS`] operations: the workload must spread keys.
pub fn linearizable(ops: &[HistOp]) -> bool {
    assert!(ops.len() <= MAX_OPS, "too many operations on one key");
    let required: u128 = ops
        .iter()
        .enumerate()
        .filter(|(_, o)| o.ret.is_some())
        .fold(0, |m, (i, _)| m | (1u128 << i));
    let mut seen = HashSet::new();
    search(ops, required, 0, &None, &mut seen)
}

fn search(
    ops: &[HistOp],
    required: u128,
    done: u128,
    state: &State,
    seen: &mut HashSet<(u128, State)>,
) -> bool {
    if done & required == required {
        return true;
    }
    if !seen.insert((done, state.clone())) {
        return false;
    }
    let min_ret = ops
        .iter()
        .enumerate()
        .filter(|(i, o)| done & (1u128 << i) == 0 && o.ret.is_some())
        .filter_map(|(_, o)| o.ret)
        .min()
        .unwrap_or(u64::MAX);
    for (i, op) in ops.iter().enumerate() {
        // A call sent at or after another's answer came after it (a client
        // sends only after its last answer, at a later tick).
        if done & (1u128 << i) != 0 || (op.invoke >= min_ret && op.ret != Some(min_ret)) {
            continue;
        }
        let (next, res) = model(state, &op.call);
        if op.res.as_ref().is_some_and(|r| *r != res) {
            continue;
        }
        if search(ops, required, done | (1u128 << i), &next, seen) {
            return true;
        }
    }
    false
}

/// Checks every key's history.
///
/// # Errors
///
/// The first key whose history is not linearizable.
pub fn check_all(
    histories: &std::collections::BTreeMap<String, Vec<HistOp>>,
) -> Result<(), NotLinearizable> {
    for (key, ops) in histories {
        if !linearizable(ops) {
            return Err(NotLinearizable {
                key: key.clone(),
                ops: ops.clone(),
            });
        }
    }
    Ok(())
}
