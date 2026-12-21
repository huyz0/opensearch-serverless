//! Closing an epoch of a node's quorum write log
//! (docs/specs/ebs-quorum-takeover T1, D1, D2, D10): seal the epoch on its
//! fragment's replicas, take `L` from a seal quorum's answers, recover the
//! entries a lagging replica lacks from one that holds them, and record
//! `closed(L)` in the node's ensemble register.
//!
//! A seal quorum (2 of 3) meets every write quorum (own copy and a peer),
//! so once one exists the old writer lands no further entry in the epoch,
//! and every entry it acked is at or below the highest `last` answered.
//! Nothing is guessed: a seal quorum not had, a read that fails or an
//! entry above the confirmed one that no answered replica holds fails the
//! close, which writes nothing to the register and is tried again from a
//! fresh seal.

mod force;
mod recover;

pub use force::Force;

use std::fmt;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::{EnsembleError, EnsembleRead, Ensembles};
use oss_format::{EnsembleFragment, EnsembleState};
use oss_quorum_log::Sealed;

use super::LogPeer;

/// Register writes a close makes before it gives up: a conflict that
/// moved the epoch's fragments starts again from the seal. A seal
/// quorum is a majority of the fragment's replicas (2 of 3).
const MAX_ATTEMPTS: u32 = 4;

/// How a close waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseConfig {
    /// How long the seal calls may take before the answers in hand decide.
    pub seal_timeout: Duration,
}

impl Default for CloseConfig {
    fn default() -> Self {
        Self {
            seal_timeout: Duration::from_millis(5000),
        }
    }
}

/// A closed epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Closed {
    /// The epoch's last entry, `None` for an epoch holding none.
    pub last: Option<u64>,
    /// Entries written to lagging replicas by this close.
    pub recovered: u64,
    /// Lagging replicas holding part of the epoch whose next entries were
    /// below every holder's trim (published) and that were sent a run
    /// starting at a holder's trim. A replica holding nothing of the
    /// epoch also starts there, and is not counted.
    pub jumped: u32,
    /// Seal answers not counted: another incarnation than the fragment's.
    pub wrong_incarnation: u32,
    /// Closed without a seal quorum, on request
    /// (docs/specs/ebs-quorum-force-close).
    pub forced: bool,
    /// Replicas that answered the seal with the fragment's incarnation.
    pub answered: u32,
    /// Whether the writer's own replica was among them: every acked entry
    /// is on it, so a forced close then loses none.
    pub own_copy: bool,
}

/// Why an epoch was not closed. Nothing was written to the register,
/// unless the register error says its outcome is unknown.
#[derive(Debug)]
pub enum CloseError {
    /// The register keeps no such epoch.
    NoSuchEpoch,
    /// The epoch names more than one fragment (an ensemble change, not
    /// closed by this slice).
    Fragments(usize),
    /// Fewer than two of the fragment's replicas answered the seal with
    /// the fragment's incarnation.
    NoSealQuorum {
        /// Replicas that answered and counted.
        answered: usize,
    },
    /// An entry up to `L` could not be read or recovered, with why.
    Recovery(String),
    /// A forced close found no proof that the replicas missing from the
    /// seal are gone, with why.
    Refused(String),
    /// The register failed or kept moving.
    Register(EnsembleError),
}

impl fmt::Display for CloseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchEpoch => f.write_str("the ensemble register keeps no such epoch"),
            Self::Fragments(n) => write!(f, "the epoch names {n} fragments"),
            Self::NoSealQuorum { answered } => {
                write!(f, "{answered} replicas answered the seal, 2 needed")
            }
            Self::Recovery(why) => write!(f, "recovering the epoch failed: {why}"),
            Self::Refused(why) => write!(f, "not closed without a seal quorum: {why}"),
            Self::Register(e) => write!(f, "closing the epoch: {e}"),
        }
    }
}

impl std::error::Error for CloseError {}

/// One replica's seal answer, counted.
#[derive(Clone, Debug)]
pub(super) struct Answer {
    pub(super) node: String,
    pub(super) incarnation: [u8; 16],
    pub(super) sealed: Sealed,
}

impl Answer {
    /// The run this replica holds: `[max(start, trim), last]`, `None` when
    /// it holds no entry of the epoch.
    pub(super) fn run(&self) -> Option<(u64, u64)> {
        let start = self.sealed.start?;
        let last = self.sealed.last?;
        let base = start.max(self.sealed.trim);
        (base <= last).then_some((base, last))
    }
}

/// Closes `epoch` of `writer`'s log in its ensemble register, or answers
/// the `L` it was closed at.
///
/// # Errors
///
/// See [`CloseError`].
pub fn close_epoch(
    ensembles: &Ensembles<'_>,
    link: &Arc<dyn LogPeer>,
    writer: &str,
    epoch: u64,
    config: CloseConfig,
) -> Result<Closed, CloseError> {
    close_with(ensembles, link, (writer, epoch), config, How::Quorum)
}

/// Closes `epoch` of `writer`'s log as [`close_epoch`] does, or, when no
/// seal quorum answers, without one where `force` and the answers prove
/// no write quorum of the epoch can form again
/// (docs/specs/ebs-quorum-force-close).
///
/// # Errors
///
/// See [`CloseError`]; [`CloseError::Refused`] when that proof is missing.
pub fn force_close_epoch(
    ensembles: &Ensembles<'_>,
    link: &Arc<dyn LogPeer>,
    (writer, epoch): (&str, u64),
    config: CloseConfig,
    force: &Force,
) -> Result<Closed, CloseError> {
    close_with(
        ensembles,
        link,
        (writer, epoch),
        config,
        How::Operator(force),
    )
}

/// Closes `epoch` of the writer's own log as [`close_epoch`] does, or,
/// when no seal quorum answers, on the proof of its own copy: the replica
/// of `writer` answered the seal with `own`, the incarnation of the journal
/// this process holds, and every other replica that did not answer is
/// either rebuilt (another incarnation) or `lapsed`, its node holding no
/// live lease (docs/specs/ebs-own-force-close). Every ack needed the own
/// copy, so closing at its last entry loses none, and once it is sealed no
/// write quorum of the epoch forms again. A silent peer whose lease is live
/// is only away, as in a rolling restart: the close waits for it. An own
/// copy holding nothing closes the epoch empty: nothing in it was acked.
///
/// # Errors
///
/// See [`CloseError`]; [`CloseError::Refused`] when the own copy did not
/// answer with `own`, or a silent peer's lease is live.
pub fn close_own_epoch(
    ensembles: &Ensembles<'_>,
    link: &Arc<dyn LogPeer>,
    (writer, epoch): (&str, u64),
    config: CloseConfig,
    (own, lapsed): (Incarnation, &Lapsed<'_>),
) -> Result<Closed, CloseError> {
    close_with(
        ensembles,
        link,
        (writer, epoch),
        config,
        How::Own { own, lapsed },
    )
}

/// A replica's incarnation, the journal it holds.
type Incarnation = [u8; 16];

/// Whether a node holds no live lease.
pub type Lapsed<'a> = dyn Fn(&str) -> bool + 'a;

/// What a close may do when no seal quorum answers.
#[derive(Clone, Copy)]
enum How<'a> {
    /// Nothing: it fails.
    Quorum,
    /// Close on an operator's word and the answers.
    Operator(&'a Force),
    /// Close on the writer's own copy, while every silent peer is lapsed.
    Own {
        own: [u8; 16],
        lapsed: &'a dyn Fn(&str) -> bool,
    },
}

fn close_with(
    ensembles: &Ensembles<'_>,
    link: &Arc<dyn LogPeer>,
    (writer, epoch): (&str, u64),
    config: CloseConfig,
    how: How<'_>,
) -> Result<Closed, CloseError> {
    let mut from = ensembles.read().map_err(CloseError::Register)?;
    let mut attempts = 0u32;
    loop {
        let e = from.epoch(epoch).ok_or(CloseError::NoSuchEpoch)?;
        if let EnsembleState::Closed(last) = e.state {
            return Ok(Closed {
                last,
                ..Closed::default()
            });
        }
        let [fragment] = e.fragments.as_slice() else {
            return Err(CloseError::Fragments(e.fragments.len()));
        };
        let (opener, fragment) = (e.opener, fragment.clone());
        let quorum = (fragment.replicas.len() / 2).saturating_add(1);
        let (answers, wrong) =
            seal_all(link, &fragment, writer, epoch, config.seal_timeout, quorum);
        let forced = answers.len() < quorum;
        if forced {
            match how {
                How::Quorum => {
                    return Err(CloseError::NoSealQuorum {
                        answered: answers.len(),
                    });
                }
                How::Operator(force) => {
                    force::allowed(&fragment, writer, &answers, &wrong, force)?;
                }
                How::Own { own, lapsed } => {
                    let lapsed = |r: &&oss_format::EnsembleReplica| {
                        r.node_id != writer && lapsed(&r.node_id)
                    };
                    let names = fragment.replicas.iter().filter(lapsed);
                    // ALLOC: the lapsed replicas of one fragment, at most three, once a forced close.
                    let lost = names.map(|r| r.node_id.clone()).collect();
                    let force = Force {
                        lost,
                        own: Some(own),
                    };
                    force::allowed(&fragment, writer, &answers, &wrong, &force)?;
                }
            }
        }
        let mut closed = recover::recover(link.as_ref(), writer, epoch, &answers)?;
        // The own copy's proof covers an empty close: no entry was acked.
        if forced && closed.last.is_none() && !matches!(how, How::Own { .. }) {
            // A forced close at no entry would drop the whole epoch on the
            // word of replicas that hold none of it (docs/specs/
            // ebs-quorum-force-close option D, left out).
            // ALLOC: one refusal's reason, once a refused close.
            return Err(CloseError::Refused(force::HOLDS_NOTHING.to_owned()));
        }
        closed.wrong_incarnation = u32::try_from(wrong.len()).unwrap_or(u32::MAX);
        closed.forced = forced;
        closed.answered = u32::try_from(answers.len()).unwrap_or(u32::MAX);
        closed.own_copy = answers.iter().any(|a| a.node == writer);
        // The close swaps on the register as read before the seal; a
        // conflict is decided afresh, never written over.
        loop {
            attempts = attempts.saturating_add(1);
            match ensembles.close(&from, epoch, &opener, closed.last) {
                Ok(_) => return Ok(closed),
                Err(EnsembleError::Conflict(now) | EnsembleError::NotSeen(now)) => {
                    let state = now
                        .epoch(epoch)
                        .filter(|e| e.opener == opener)
                        .map(|e| e.state);
                    if state == Some(EnsembleState::Closed(closed.last)) {
                        // Ours landed late, or another close at the same
                        // entry: this close's counts stand.
                        return Ok(closed);
                    }
                    if let Some(EnsembleState::Closed(last)) = state {
                        return Ok(Closed {
                            last,
                            ..Closed::default()
                        });
                    }
                    if attempts >= MAX_ATTEMPTS {
                        return Err(CloseError::Register(EnsembleError::Conflict(now)));
                    }
                    let moved = moved(&now, epoch, &opener, &fragment);
                    from = now;
                    if moved {
                        break;
                    }
                }
                Err(e) => return Err(CloseError::Register(e)),
            }
        }
    }
}

/// Whether `now` closed the epoch or changed what it was sealed as: the
/// close then starts again from the register as it is.
fn moved(now: &EnsembleRead, epoch: u64, opener: &[u8; 16], fragment: &EnsembleFragment) -> bool {
    now.epoch(epoch).is_none_or(|e| {
        &e.opener != opener
            || e.state != EnsembleState::Open
            || e.fragments.as_slice() != std::slice::from_ref(fragment)
    })
}

/// Seals the epoch on every replica of `fragment` at once and waits, up
/// to the timeout, for a seal quorum; answers already in when it forms
/// count too. Answers the seals with the fragment's incarnation, and how
/// many came with another.
fn seal_all(
    link: &Arc<dyn LogPeer>,
    fragment: &EnsembleFragment,
    writer: &str,
    epoch: u64,
    timeout: Duration,
    quorum: usize,
) -> (Vec<Answer>, Vec<String>) {
    let (tx, rx) = mpsc::sync_channel(fragment.replicas.len());
    for replica in &fragment.replicas {
        let (tx, link) = (tx.clone(), Arc::clone(link));
        // ALLOC: the replica's and writer's names, once a seal call.
        let (node, writer) = (replica.node_id.clone(), writer.to_owned());
        let incarnation = replica.incarnation;
        // A call the transport bounds by its timeout; one that outlives
        // this close only finds the channel gone.
        let spawned = std::thread::Builder::new()
            .name("quorum-log-seal".into())
            .spawn(move || {
                let answer = link.seal(&node, &writer, epoch);
                let _ = tx.send((node, incarnation, answer));
            });
        drop(spawned);
    }
    drop(tx);
    let deadline = Instant::now().checked_add(timeout);
    // ALLOC: one answer a replica, at most a fragment's three.
    let mut answers = Vec::with_capacity(fragment.replicas.len());
    // ALLOC: one name a replica, at most a fragment's three.
    let mut wrong = Vec::new();
    loop {
        let wait = if answers.len() >= quorum {
            // A quorum in hand: the answers already here count too.
            Duration::ZERO
        } else {
            deadline.map_or(timeout, |d| d.saturating_duration_since(Instant::now()))
        };
        let got = if wait.is_zero() {
            rx.try_recv().map_err(|_| ())
        } else {
            rx.recv_timeout(wait).map_err(|_| ())
        };
        let Ok((node, incarnation, answer)) = got else {
            break;
        };
        match answer {
            Ok(Ok(sealed)) if sealed.incarnation == incarnation => answers.push(Answer {
                node,
                incarnation,
                sealed,
            }),
            Ok(Ok(_)) => wrong.push(node),
            Ok(Err(_)) | Err(_) => {}
        }
    }
    (answers, wrong)
}
