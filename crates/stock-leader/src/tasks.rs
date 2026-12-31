//! The queue of cluster-state update tasks, as 3.10.0's `TaskBatcher`
//! keeps it over a `PrioritizedOpenSearchThreadPoolExecutor`.
//!
//! Each submission becomes one queued run, ordered by priority, then by
//! when it came. A run that comes up takes every queued task of its
//! batching key, its own and those submitted after it, so one execution
//! handles them together; a later run of that key finds its tasks taken
//! and is skipped. A submission with a time-out leaves the queue when it
//! expires, its tasks with it. Unlike the Java, the queue is bounded: a
//! submission that would hold more than the limit is refused whole, and
//! a batch removes every run of its key at once, so no run outlives its
//! tasks (the Java keeps such runs until they come up, and lists them).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::ops::Bound;

/// `Priority`: the order runs come up in, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// `IMMEDIATE`.
    Immediate,
    /// `URGENT`.
    Urgent,
    /// `HIGH`.
    High,
    /// `NORMAL`.
    Normal,
    /// `LOW`.
    Low,
    /// `LANGUID`.
    Languid,
}

impl Priority {
    /// The Java's name, as `_cluster/pending_tasks` shows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Immediate => "IMMEDIATE",
            Self::Urgent => "URGENT",
            Self::High => "HIGH",
            Self::Normal => "NORMAL",
            Self::Low => "LOW",
            Self::Languid => "LANGUID",
        }
    }

    /// The byte the Java writes (`Priority.writeTo`).
    pub fn byte(self) -> u8 {
        match self {
            Self::Immediate => 0,
            Self::Urgent => 1,
            Self::High => 2,
            Self::Normal => 3,
            Self::Low => 4,
            Self::Languid => 5,
        }
    }
}

/// One task's identity in the queue, in submission order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub u64);

/// A task waiting in the queue or handed out in a batch.
#[derive(Debug, Clone, PartialEq)]
pub struct Queued<T> {
    /// Its identity.
    pub id: TaskId,
    /// The submission's source (`"create-index [logs]"`).
    pub source: String,
    /// The submission's priority.
    pub priority: Priority,
    /// When it was submitted, in the host's milliseconds.
    pub submitted_ms: u64,
    /// The submission's time-out, if it has one.
    pub timeout_ms: Option<u64>,
    /// The task itself.
    pub task: T,
}

/// Every queued task of one batching key, in submission order.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch<K, T> {
    /// The batching key, which names the executor.
    pub key: K,
    /// The source of the run that came up.
    pub source: String,
    /// Its tasks.
    pub tasks: Vec<Queued<T>>,
}

/// A row of `_cluster/pending_tasks` (`PendingClusterTask`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTask {
    /// The run's place in submission order.
    pub insert_order: u64,
    /// Its priority.
    pub priority: Priority,
    /// Its source.
    pub source: String,
    /// Milliseconds since it was submitted.
    pub age_ms: u64,
    /// Whether it is the batch being executed or published.
    pub executing: bool,
    /// Milliseconds since it started executing; 0 while it waits.
    pub execution_ms: u64,
}

/// Why a submission was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    /// The submission holds no task.
    Empty,
    /// Taking it would hold more than `limit` tasks (`queued` are held).
    Full {
        /// Tasks held now.
        queued: usize,
        /// The bound.
        limit: usize,
    },
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("a submission must hold a task"),
            Self::Full { queued, limit } => write!(
                f,
                "the cluster manager's task queue holds {queued} tasks, at its limit of {limit}"
            ),
        }
    }
}

impl std::error::Error for SubmitError {}

/// A queued run: one submission.
#[derive(Debug)]
struct Run<K> {
    key: K,
    ids: Vec<TaskId>,
    source: String,
    submitted_ms: u64,
    deadline_ms: Option<u64>,
}

/// The batch handed out and not yet finished.
#[derive(Debug)]
struct Executing {
    order: u64,
    priority: Priority,
    source: String,
    submitted_ms: u64,
    started_ms: u64,
}

/// Where a run sits: its priority and its place in submission order.
type At = (Priority, u64);

/// The queue of cluster-state update tasks.
#[derive(Debug)]
pub struct TaskQueue<K, T> {
    limit: usize,
    next_id: u64,
    last_order: u64,
    runs: BTreeMap<At, Run<K>>,
    runs_of_key: HashMap<K, Vec<At>>,
    deadlines: BTreeMap<(u64, u64), At>,
    by_key: HashMap<K, Vec<Queued<T>>>,
    queued: usize,
    executing: Option<Executing>,
}

impl<K: Hash + Eq + Clone, T> TaskQueue<K, T> {
    /// An empty queue holding at most `limit` tasks.
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            next_id: 0,
            last_order: 0,
            runs: BTreeMap::new(),
            runs_of_key: HashMap::new(),
            deadlines: BTreeMap::new(),
            by_key: HashMap::new(),
            queued: 0,
            executing: None,
        }
    }

    /// Tasks waiting, not counting a batch handed out.
    pub fn len(&self) -> usize {
        self.queued
    }

    /// Whether `tasks` more tasks fit under the limit, so
    /// [`TaskQueue::submit`] would not refuse them as full.
    pub fn has_room(&self, tasks: usize) -> bool {
        self.queued.saturating_add(tasks) <= self.limit
    }

    /// Whether no task waits.
    pub fn is_empty(&self) -> bool {
        self.queued == 0
    }

    /// Runs held, counted by key; never more than tasks waiting.
    pub fn runs(&self) -> usize {
        self.runs_of_key.values().map(Vec::len).sum()
    }

    /// Queues `tasks` under `key` as one run (`submitTasks`); with a
    /// time-out they leave the queue `timeout_ms` after `now_ms` unless
    /// taken first. Returns their identities, in order.
    ///
    /// # Errors
    ///
    /// [`SubmitError::Empty`] for no task, [`SubmitError::Full`] when the
    /// queue would hold more than its limit; nothing is queued then.
    pub fn submit(
        &mut self,
        key: K,
        priority: Priority,
        source: &str,
        tasks: Vec<T>,
        now_ms: u64,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<TaskId>, SubmitError> {
        if tasks.is_empty() {
            return Err(SubmitError::Empty);
        }
        let queued = self.queued;
        if queued.saturating_add(tasks.len()) > self.limit {
            return Err(SubmitError::Full {
                queued,
                limit: self.limit,
            });
        }
        self.queued = queued.saturating_add(tasks.len());
        // ALLOC: one id per task of a submission the bound above admitted.
        let mut ids = Vec::with_capacity(tasks.len());
        let entries = self.by_key.entry(key.clone()).or_default();
        for task in tasks {
            let id = TaskId(self.next_id);
            self.next_id = self.next_id.saturating_add(1);
            ids.push(id);
            // ALLOC: the queue holds at most `limit` tasks.
            entries.push(Queued {
                id,
                source: source.to_owned(),
                priority,
                submitted_ms: now_ms,
                timeout_ms,
                task,
            });
        }
        self.last_order = self.last_order.saturating_add(1);
        let at = (priority, self.last_order);
        let deadline_ms = timeout_ms.map(|t| now_ms.saturating_add(t));
        if let Some(deadline) = deadline_ms {
            // ALLOC: one deadline per run; runs never outnumber tasks.
            self.deadlines.insert((deadline, self.last_order), at);
        }
        // ALLOC: one place per run; runs never outnumber tasks.
        self.runs_of_key.entry(key.clone()).or_default().push(at);
        self.runs.insert(
            at,
            Run {
                key,
                ids: ids.clone(),
                source: source.to_owned(),
                submitted_ms: now_ms,
                deadline_ms,
            },
        );
        Ok(ids)
    }

    /// The next batch (`runIfNotProcessed`), at `now_ms`: the most urgent,
    /// oldest run, with every queued task of its key, whose other runs go
    /// too. The batch counts as executing until [`TaskQueue::finished`].
    pub fn next_batch(&mut self, now_ms: u64) -> Option<Batch<K, T>> {
        let ((priority, order), run) = self.runs.pop_first()?;
        for at in self.runs_of_key.remove(&run.key).unwrap_or_default() {
            if let Some(other) = self.runs.remove(&at)
                && let Some(deadline) = other.deadline_ms
            {
                self.deadlines.remove(&(deadline, at.1));
            }
        }
        if let Some(deadline) = run.deadline_ms {
            self.deadlines.remove(&(deadline, order));
        }
        let tasks = self.by_key.remove(&run.key).unwrap_or_default();
        self.queued = self.queued.saturating_sub(tasks.len());
        self.executing = Some(Executing {
            order,
            priority,
            source: run.source.clone(),
            submitted_ms: run.submitted_ms,
            started_ms: now_ms,
        });
        Some(Batch {
            key: run.key,
            source: run.source,
            tasks,
        })
    }

    /// The batch handed out is done: executed and, if it changed the
    /// state, published.
    pub fn finished(&mut self) {
        self.executing = None;
    }

    /// When the next time-out falls, for the host's timer.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.deadlines.keys().next().map(|(deadline, _)| *deadline)
    }

    /// The tasks whose submission's time-out passed by `now_ms`, removed
    /// from the queue (`onTimeoutInternal`), in submission order.
    pub fn expire(&mut self, now_ms: u64) -> Vec<Queued<T>> {
        let mut expired = Vec::new();
        while let Some(entry) = self.deadlines.first_entry() {
            if entry.key().0 > now_ms {
                break;
            }
            let at = entry.remove();
            let Some(run) = self.runs.remove(&at) else {
                continue;
            };
            if let Some(places) = self.runs_of_key.get_mut(&run.key) {
                places.retain(|place| *place != at);
            }
            let Some(entries) = self.by_key.get_mut(&run.key) else {
                continue;
            };
            let ids: HashSet<TaskId> = run.ids.into_iter().collect();
            let (gone, kept): (Vec<_>, Vec<_>) =
                entries.drain(..).partition(|task| ids.contains(&task.id));
            self.queued = self.queued.saturating_sub(gone.len());
            expired.extend(gone);
            if kept.is_empty() {
                self.by_key.remove(&run.key);
                self.runs_of_key.remove(&run.key);
            } else {
                *entries = kept;
            }
        }
        expired.sort_by_key(|task| task.id);
        expired
    }

    /// Every queued task, removed, in submission order: the node stopped
    /// being the manager, so none of them may run here.
    pub fn drain(&mut self) -> Vec<Queued<T>> {
        self.runs.clear();
        self.runs_of_key.clear();
        self.deadlines.clear();
        self.queued = 0;
        let mut all: Vec<Queued<T>> = self.by_key.drain().flat_map(|(_, tasks)| tasks).collect();
        all.sort_by_key(|task| task.id);
        all
    }

    /// What `pendingTasks()` would list, without listing it: how many
    /// (the batch executing and every run), and how long the oldest run
    /// still waiting has waited (`getMaxTaskWaitTime`).
    pub fn load(&self, now_ms: u64) -> (usize, u64) {
        // Runs sit by priority, then submission: the oldest of each
        // priority is its first, so one look per priority finds it.
        let mut oldest_at: Option<u64> = None;
        let mut from = self.runs.iter().next();
        while let Some(((priority, _), run)) = from {
            oldest_at = Some(oldest_at.map_or(run.submitted_ms, |at| at.min(run.submitted_ms)));
            from = self
                .runs
                .range((Bound::Excluded((*priority, u64::MAX)), Bound::Unbounded))
                .next();
        }
        let oldest = oldest_at.map_or(0, |at| now_ms.saturating_sub(at));
        let count = self
            .runs
            .len()
            .saturating_add(usize::from(self.executing.is_some()));
        (count, oldest)
    }

    /// `pendingTasks()`: the batch executing first, then every run, most
    /// urgent and oldest first.
    pub fn pending(&self, now_ms: u64) -> Vec<PendingTask> {
        let executing = self.executing.iter().map(|run| PendingTask {
            insert_order: run.order,
            priority: run.priority,
            source: run.source.clone(),
            age_ms: now_ms.saturating_sub(run.submitted_ms),
            executing: true,
            execution_ms: now_ms.saturating_sub(run.started_ms),
        });
        let waiting = self
            .runs
            .iter()
            .map(|((priority, order), run)| PendingTask {
                insert_order: *order,
                priority: *priority,
                source: run.source.clone(),
                age_ms: now_ms.saturating_sub(run.submitted_ms),
                executing: false,
                execution_ms: 0,
            });
        executing.chain(waiting).collect()
    }
}
