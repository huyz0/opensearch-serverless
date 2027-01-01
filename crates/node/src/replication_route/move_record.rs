//! A slot move's record (`docs/specs/serverless-clusters` AC-39): where a
//! move from this cluster stands and which run drives it. The moves still
//! open live in one register, `<base>slot-moves/open`, each entry moved by
//! compare-and-swap; a move that ended is written once to
//! `<base>slot-moves/<id>` and then leaves the open register. Reading every
//! open move is one GET, with no LIST.
//!
//! A run takes a move by naming it; another run naming the same span and
//! target takes it over (a resumed run, or one calling the move off), and
//! the run it took it from is refused at its next step. A span overlapping
//! an open move of another span or target is refused, so one cluster never
//! has two moves of one slot open.

#[path = "move_record_json.rs"]
mod json;
pub(super) use json::{open_json, parse_open};

/// The most moves open at once from one cluster.
pub(super) const MAX_OPEN: usize = 32;
/// The most bytes of the open register; [`MAX_OPEN`] entries fit.
pub(super) const MAX_OPEN_BYTES: usize = 64 << 10;
/// The most bytes of a run id.
const MAX_RUN_BYTES: usize = 64;
/// The format of an entry this build writes, but for a kept one. An entry
/// of a later format is refused, not rewritten: a node would drop the
/// fields it does not know.
const FORMAT: u64 = 1;
/// The format of an entry kept after it ended ([`Entry::kept`]): a build
/// that does not know it refuses the register instead of sweeping the
/// entry out, so its warning is not lost.
const KEPT_FORMAT: u64 = 2;
/// The most bytes the names a retire left take in an entry's JSON, each
/// counted escaped with its quotes and comma, so 32 entries with their
/// progress fit [`MAX_OPEN_BYTES`].
const MAX_LEFT_NAMES_BYTES: usize = 512;

/// Where a move stands, each step following the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// The span moves to the target; follows run.
    Moving,
    /// Writes in the span are refused; seals and lands run.
    Frozen,
    /// The target owns the span; the source's copies wait to be retired.
    Flipped,
    /// The source's copies are being retired.
    Retiring,
    /// The source holds no copy: the move ended.
    Retired,
    /// The move is being called off.
    CallingOff,
    /// The span went back to the source: the move ended.
    CalledOff,
}

impl Step {
    const ALL: [Self; 7] = [
        Self::Moving,
        Self::Frozen,
        Self::Flipped,
        Self::Retiring,
        Self::Retired,
        Self::CallingOff,
        Self::CalledOff,
    ];

    /// The step's name in the record and in the routes.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Moving => "moving",
            Self::Frozen => "frozen",
            Self::Flipped => "flipped",
            Self::Retiring => "retiring",
            Self::Retired => "retired",
            Self::CallingOff => "calling_off",
            Self::CalledOff => "called_off",
        }
    }

    /// The step named `name`.
    pub(super) fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }

    /// Whether the move ended at this step, and leaves the open register.
    pub(super) fn ends(self) -> bool {
        matches!(self, Self::Retired | Self::CalledOff)
    }

    /// Whether a move may go from `self` to `next`. A step asked again is
    /// allowed, so a run whose answer was lost asks it again; nothing goes
    /// back, and a flipped move is never called off. A move being called
    /// off may still be found flipped, when the map shows the flip (a run
    /// flipped it and stopped before its record said so): the record
    /// follows the map.
    fn may_go_to(self, next: Self) -> bool {
        self == next
            || matches!(
                (self, next),
                (Self::Moving, Self::Frozen | Self::CallingOff)
                    | (Self::Frozen, Self::Flipped | Self::CallingOff)
                    | (Self::Flipped, Self::Retiring | Self::Retired)
                    | (Self::Retiring, Self::Retired)
                    | (Self::CallingOff, Self::CalledOff | Self::Flipped)
            )
    }
}

/// One move from this cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) lo: u16,
    pub(super) hi: u16,
    /// This cluster's id, as the map names it.
    pub(super) source: String,
    pub(super) target: String,
    /// The run that drives the move.
    pub(super) run: String,
    pub(super) step: Step,
    /// The map epoch this cluster read when the move was first named.
    pub(super) start_epoch: u64,
    pub(super) started_ms: u64,
    /// This node's clock when the move was written frozen here.
    pub(super) frozen_ms: Option<u64>,
    /// The map epoch, and this node's clock, when the flip was written here.
    pub(super) flip_epoch: Option<u64>,
    pub(super) flip_ms: Option<u64>,
    /// When the move ended.
    pub(super) ended_ms: Option<u64>,
    /// How far the retire of the source's copies went.
    pub(super) retire: Progress,
    /// The names the run sealed, posted in parts (AC-42).
    pub(super) names: Manifest,
}

/// The names a run sealed, as it posted them: parts `0..parts` are
/// written, and `done` says no part follows. A retire reads a done list
/// instead of paging the catalog. An older build rewriting the entry drops
/// it, and its retire pages the catalog: it costs LISTs, nothing else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Manifest {
    pub(super) parts: u32,
    pub(super) done: bool,
}

/// How far a retire of a move's copies went: its checkpoint.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Progress {
    /// The catalog name the retire's pages go on after.
    pub(super) cursor: Option<String>,
    /// The copies retired.
    pub(super) retired: u64,
    /// The names left: not indices this move sealed.
    pub(super) left: u64,
    /// Of them, indices sealed for a move, but not by this one: they keep
    /// the move open, so a move back is refused until they are retired.
    pub(super) sealed_left: u64,
    /// The first names left, up to [`MAX_LEFT_NAMES_BYTES`].
    pub(super) left_names: Vec<String>,
    /// Every page was walked.
    pub(super) walked: bool,
}

impl Progress {
    /// Counts `name` as left, kept by name while there is room.
    pub(super) fn leave(&mut self, name: &str) {
        self.left = self.left.saturating_add(1);
        if self.left_names.iter().any(|n| n == name) {
            return;
        }
        let held: usize = self.left_names.iter().map(|n| escaped_len(n)).sum();
        if held.saturating_add(escaped_len(name)) <= MAX_LEFT_NAMES_BYTES {
            // ALLOC: one name, within MAX_LEFT_NAMES_BYTES an entry.
            self.left_names.push(name.to_owned());
        }
    }
}

/// The bytes `name` takes in a JSON list: escaped, quoted, with its comma.
fn escaped_len(name: &str) -> usize {
    let escaped: usize = name
        .chars()
        .map(|c| match c {
            '"' | '\\' => 2,
            c if c < ' ' => 6,
            c => c.len_utf8(),
        })
        .sum();
    escaped.saturating_add(3)
}

impl Entry {
    /// Whether the move ended retired with names left (aliases, data
    /// streams, indices not sealed): it stays in the open register, where
    /// health warns of it, until an administrator acknowledges it.
    pub(super) fn kept(&self) -> bool {
        self.step == Step::Retired && self.retire.left > 0
    }

    /// The move's id: its span, target, start epoch and start time, so a
    /// move opened again at the same epoch after one ended is another.
    pub(super) fn id(&self) -> String {
        // ALLOC: one id a call, a few dozen bytes.
        format!(
            "{}-{}-{}-{}-{}",
            self.lo, self.hi, self.target, self.start_epoch, self.started_ms
        )
    }

    fn overlaps(&self, lo: u16, hi: u16) -> bool {
        self.lo <= hi && lo <= self.hi
    }
}

/// Why a run's ask of a move is refused.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// Another open move holds a slot of the span: its id.
    Overlaps(String),
    /// [`MAX_OPEN`] moves are open.
    Full,
    /// No open move has this id.
    NotOpen,
    /// Another run took the move: its id.
    Taken(String),
    /// The move cannot go from its step to the one asked.
    Order(Step, Step),
    /// A run id that is empty or too long.
    BadRun,
}

impl Refusal {
    /// The refusal in words.
    pub(super) fn reason(&self, id: &str) -> String {
        // ALLOC: error path; one message.
        match self {
            Self::Overlaps(other) => {
                format!("an open slot move [{other}] holds a slot of this span; end it first")
            }
            Self::Full => format!(
                "{MAX_OPEN} slot moves are open from this cluster: end one, or acknowledge a retired one that left names (POST {ACKNOWLEDGE}?id=)"
            ),
            Self::NotOpen => format!("no slot move [{id}] is open from this cluster"),
            Self::Taken(run) => format!("slot move [{id}] is driven by run [{run}]"),
            Self::Order(from, to) => format!(
                "slot move [{id}] is {}; it does not go to {}",
                from.name(),
                to.name()
            ),
            Self::BadRun => format!("a run id is 1 to {MAX_RUN_BYTES} bytes"),
        }
    }
}

/// The route that takes a kept move out of the open register.
pub(super) const ACKNOWLEDGE: &str = "/_serverless/slot_moves/_record/_acknowledge";

/// What a run names: a span from this cluster to a target.
pub(super) struct Named<'a> {
    pub(super) lo: u16,
    pub(super) hi: u16,
    pub(super) source: &'a str,
    pub(super) target: &'a str,
    pub(super) run: &'a str,
}

/// Takes the move `named` names for its run: an open move of the same span
/// and target is taken over, else a new one opens at `epoch`. The index of
/// the entry in `open`, and whether it is new.
///
/// # Errors
///
/// The span overlaps another open move, the register is full, or the run
/// id is not one.
pub(super) fn take(
    open: &mut Vec<Entry>,
    named: &Named<'_>,
    epoch: u64,
    now_ms: u64,
) -> Result<(usize, bool), Refusal> {
    check_run(named.run)?;
    for (i, entry) in open.iter_mut().enumerate() {
        if entry.step.ends() || !entry.overlaps(named.lo, named.hi) {
            continue;
        }
        if (entry.lo, entry.hi) != (named.lo, named.hi) || entry.target != named.target {
            return Err(Refusal::Overlaps(entry.id()));
        }
        // Another run before the flip seals its own names: the list of the
        // run before it is dropped, so the retire walks unless the new run
        // posts one (AC-42).
        if entry.run != named.run && matches!(entry.step, Step::Moving | Step::Frozen) {
            entry.names = Manifest::default();
        }
        named.run.clone_into(&mut entry.run);
        return Ok((i, false));
    }
    if open.len() >= MAX_OPEN {
        return Err(Refusal::Full);
    }
    open.push(Entry {
        lo: named.lo,
        hi: named.hi,
        source: named.source.to_owned(),
        target: named.target.to_owned(),
        run: named.run.to_owned(),
        step: Step::Moving,
        start_epoch: epoch,
        started_ms: now_ms,
        frozen_ms: None,
        flip_epoch: None,
        flip_ms: None,
        ended_ms: None,
        retire: Progress::default(),
        names: Manifest::default(),
    });
    Ok((open.len().saturating_sub(1), true))
}

fn check_run(run: &str) -> Result<(), Refusal> {
    if run.is_empty() || run.len() > MAX_RUN_BYTES {
        return Err(Refusal::BadRun);
    }
    Ok(())
}

/// Moves the open move `id`, driven by `run`, to `next`, stamped with this
/// node's `epoch` and clock: the entry as moved. An ended move stays in
/// `open` at its last step until [`take_ended`] takes it out, once its
/// ended record is written.
///
/// # Errors
///
/// No such move, another run drives it, or the step does not follow.
pub(super) fn step(
    open: &mut [Entry],
    id: &str,
    run: &str,
    next: Step,
    epoch: u64,
    now_ms: u64,
) -> Result<Entry, Refusal> {
    let i = open
        .iter()
        .position(|e| e.id() == id)
        .ok_or(Refusal::NotOpen)?;
    let entry = open.get_mut(i).ok_or(Refusal::NotOpen)?;
    if entry.run != run {
        return Err(Refusal::Taken(entry.run.clone()));
    }
    if !entry.step.may_go_to(next) {
        return Err(Refusal::Order(entry.step, next));
    }
    if entry.step != next {
        match next {
            Step::Frozen => entry.frozen_ms = Some(now_ms),
            Step::Flipped => {
                entry.flip_epoch = Some(epoch);
                entry.flip_ms = Some(now_ms);
            }
            Step::Retired | Step::CalledOff => entry.ended_ms = Some(now_ms),
            _ => {}
        }
        entry.step = next;
    }
    Ok(entry.clone())
}

/// Writes the retire `progress` of the open move `id`, driven by `run` and
/// retiring: the entry as written.
///
/// # Errors
///
/// No such move, another run drives it, or it is not retiring.
pub(super) fn checkpoint(
    open: &mut [Entry],
    id: &str,
    run: &str,
    progress: &Progress,
) -> Result<Entry, Refusal> {
    let entry = open
        .iter_mut()
        .find(|e| e.id() == id)
        .ok_or(Refusal::NotOpen)?;
    if entry.run != run {
        return Err(Refusal::Taken(entry.run.clone()));
    }
    if entry.step != Step::Retiring {
        return Err(Refusal::Order(entry.step, Step::Retiring));
    }
    progress.clone_into(&mut entry.retire);
    Ok(entry.clone())
}

/// Takes the ended moves out of `open`, for the caller to write each one's
/// record before `open` is written without them; a [kept](Entry::kept) one
/// stays.
pub(super) fn take_ended(open: &mut Vec<Entry>) -> Vec<Entry> {
    let (ended, kept) = std::mem::take(open)
        .into_iter()
        .partition(|e| e.step.ends() && !e.kept());
    *open = kept;
    ended
}

#[cfg(test)]
#[path = "move_record_tests.rs"]
mod tests;
