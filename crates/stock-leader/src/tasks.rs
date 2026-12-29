//! The queue of cluster-state update tasks, as 3.10.0's `TaskBatcher`
//! keeps it over a `PrioritizedOpenSearchThreadPoolExecutor`.
//!
//! Each submission becomes one queued run, ordered by priority, then by
//! when it came. A run that comes up takes every queued task of its
//! batching key, its own and those submitted after it, so one execution
//! handles them together; a later run of that key finds its tasks taken
//! and is skipped. A submission with a time-out leaves the queue when it
//! expires, its tasks with it. Unlike the Java, the queue is bounded: a
//! submission that would hold more than the limit is refused whole.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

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
    first: TaskId,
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
}

/// The queue of cluster-state update tasks.
#[derive(Debug)]
pub struct TaskQueue<K, T> {
    limit: usize,
    next_id: u64,
    next_order: u64,
    runs: BTreeMap<(Priority, u64), Run<K>>,
    by_key: HashMap<K, Vec<Queued<T>>>,
    queued: HashMap<TaskId, K>,
    executing: Option<Executing>,
}

impl<K: Hash + Eq + Clone, T> TaskQueue<K, T> {
    /// An empty queue holding at most `limit` tasks.
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            next_id: 0,
            next_order: 0,
            runs: BTreeMap::new(),
            by_key: HashMap::new(),
            queued: HashMap::new(),
            executing: None,
        }
    }

    /// Tasks waiting, not counting a batch handed out.
    pub fn len(&self) -> usize {
        self.queued.len()
    }

    /// Whether no task waits.
    pub fn is_empty(&self) -> bool {
        self.queued.is_empty()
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
        let first = TaskId(self.next_id);
        if tasks.is_empty() {
            return Err(SubmitError::Empty);
        }
        let queued = self.queued.len();
        if queued.saturating_add(tasks.len()) > self.limit {
            return Err(SubmitError::Full {
                queued,
                limit: self.limit,
            });
        }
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
            self.queued.insert(id, key.clone());
        }
        let order = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        self.runs.insert(
            (priority, order),
            Run {
                key,
                first,
                ids: ids.clone(),
                source: source.to_owned(),
                submitted_ms: now_ms,
                deadline_ms: timeout_ms.map(|t| now_ms.saturating_add(t)),
            },
        );
        Ok(ids)
    }

    /// The next batch (`runIfNotProcessed`): the most urgent, oldest run
    /// whose first task is still queued, with every queued task of its
    /// key. Runs whose tasks were taken by an earlier batch are dropped.
    /// The batch counts as executing until [`TaskQueue::finished`].
    pub fn next_batch(&mut self) -> Option<Batch<K, T>> {
        while let Some(((priority, order), run)) = self.runs.pop_first() {
            if !self.queued.contains_key(&run.first) {
                continue;
            }
            let tasks = self.by_key.remove(&run.key).unwrap_or_default();
            for task in &tasks {
                self.queued.remove(&task.id);
            }
            self.executing = Some(Executing {
                order,
                priority,
                source: run.source.clone(),
                submitted_ms: run.submitted_ms,
            });
            return Some(Batch {
                key: run.key,
                source: run.source,
                tasks,
            });
        }
        None
    }

    /// The batch handed out is done: executed and, if it changed the
    /// state, published.
    pub fn finished(&mut self) {
        self.executing = None;
    }

    /// The tasks whose submission's time-out passed by `now_ms`, removed
    /// from the queue (`onTimeoutInternal`), in submission order.
    pub fn expire(&mut self, now_ms: u64) -> Vec<Queued<T>> {
        let due: Vec<(Priority, u64)> = self
            .runs
            .iter()
            .filter(|(_, run)| run.deadline_ms.is_some_and(|d| d <= now_ms))
            .map(|(at, _)| *at)
            .collect();
        let mut expired = Vec::new();
        for at in due {
            let Some(run) = self.runs.remove(&at) else {
                continue;
            };
            let Some(entries) = self.by_key.get_mut(&run.key) else {
                continue;
            };
            let mut kept = Vec::with_capacity(entries.len());
            for task in entries.drain(..) {
                if run.ids.contains(&task.id) {
                    self.queued.remove(&task.id);
                    expired.push(task);
                } else {
                    kept.push(task);
                }
            }
            if kept.is_empty() {
                self.by_key.remove(&run.key);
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
        self.queued.clear();
        let mut all: Vec<Queued<T>> = self.by_key.drain().flat_map(|(_, tasks)| tasks).collect();
        all.sort_by_key(|task| task.id);
        all
    }

    /// `pendingTasks()`: the batch executing first, then every run still
    /// holding a task, most urgent and oldest first.
    pub fn pending(&self, now_ms: u64) -> Vec<PendingTask> {
        let executing = self.executing.iter().map(|run| PendingTask {
            insert_order: run.order,
            priority: run.priority,
            source: run.source.clone(),
            age_ms: now_ms.saturating_sub(run.submitted_ms),
            executing: true,
        });
        let waiting = self
            .runs
            .iter()
            .filter(|(_, run)| run.ids.iter().any(|id| self.queued.contains_key(id)))
            .map(|((priority, order), run)| PendingTask {
                insert_order: *order,
                priority: *priority,
                source: run.source.clone(),
                age_ms: now_ms.saturating_sub(run.submitted_ms),
                executing: false,
            });
        executing.chain(waiting).collect()
    }
}
