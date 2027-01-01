//! The service that runs cluster-state update tasks on the elected
//! manager, as 3.10.0's `ClusterManagerService.runTasks` does: one batch at
//! a time over the current state, the versions of a changed state patched
//! (`patchVersions`), the state published, and each task told how it went
//! once the publication ends.
//!
//! Sans-IO: the host submits tasks, calls [`ManagerService::run_next`]
//! when no publication is in flight, publishes what it returns, reports
//! the publication's end through [`ManagerService::published`], and calls
//! [`ManagerService::expire`] on its clock.

use std::hash::Hash;

use oss_stock_cluster_state::ClusterState;

use crate::tasks::{Batch, PendingTask, Priority, Queued, SubmitError, TaskId, TaskQueue};

/// Why a task did not take effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskFailure {
    /// The node is not (or no longer) the elected manager
    /// (`NotClusterManagerException`), so the sender retries elsewhere.
    NotClusterManager,
    /// The state that held it was not committed
    /// (`FailedToCommitClusterStateException`).
    FailedToCommit(String),
    /// It waited longer than its time-out
    /// (`ProcessClusterEventTimeoutException`).
    TimedOut {
        /// The time-out, in milliseconds.
        timeout_ms: u64,
    },
    /// Its executor refused it, with the executor's reason.
    Refused(String),
    /// A metadata service refused it with the exception the Java throws,
    /// its cause and the index it names.
    Metadata(Box<oss_stock_metadata::Failure>),
    /// The queue had no room for it (`ClusterManagerThrottlingException`,
    /// which the sender retries with a back-off).
    Throttled(String),
    /// Its executor refused it with the exception the Java throws, named
    /// by its simple class name, so a sender can act on its type
    /// (`NodeDecommissionedException` stops a joiner's attempts).
    Exception {
        /// The Java exception's simple class name.
        exception: &'static str,
        /// Its message.
        message: String,
    },
}

/// What an executor made of a batch (`ClusterTasksResult`).
#[derive(Debug, Clone, PartialEq)]
pub struct BatchResult {
    /// The state after the batch; `None` when nothing changed.
    pub state: Option<NextState>,
    /// One outcome per task, in the batch's order; a task with none is
    /// refused, and outcomes past the last task are ignored.
    pub outcomes: Vec<Result<(), TaskFailure>>,
}

/// A changed state, with what changed in it, as the Java tells by
/// identity when it patches versions.
#[derive(Debug, Clone, PartialEq)]
pub struct NextState {
    /// The state, versions not yet patched.
    pub state: ClusterState,
    /// Whether the routing table changed.
    pub routing_changed: bool,
    /// Whether the metadata changed.
    pub metadata_changed: bool,
}

/// The executors, one per batching key (`ClusterStateTaskExecutor`).
pub trait TaskExecutors<K, T> {
    /// Runs `tasks`, all of batching key `key`, over `state`.
    fn execute(&mut self, key: &K, state: &ClusterState, tasks: &[Queued<T>]) -> BatchResult;
}

/// A task with its outcome.
pub type Outcome<T> = (Queued<T>, Result<(), TaskFailure>);

/// What [`ManagerService::run_next`] did.
#[derive(Debug, PartialEq)]
pub enum Step<T> {
    /// No task waits, or a publication is in flight.
    Idle,
    /// The batch changed nothing; every task has its outcome.
    Done(Vec<Outcome<T>>),
    /// Publish `state`; the tasks the executor took wait for
    /// [`ManagerService::published`], and those it refused are told now
    /// (`notifyFailedTasks`).
    Publish {
        /// The state to publish.
        state: Box<ClusterState>,
        /// The tasks the executor refused.
        refused: Vec<(Queued<T>, TaskFailure)>,
    },
}

/// A publication's end, for the tasks it carried.
#[derive(Debug, PartialEq)]
pub struct Published<K, T> {
    /// The batching key, whose executor may act on the commit
    /// (`clusterStatePublished`).
    pub key: K,
    /// Each task the executor took, `Ok` once committed, else
    /// `FailedToCommit`.
    pub outcomes: Vec<Outcome<T>>,
}

/// A batch whose state is being published.
#[derive(Debug)]
struct InFlight<K, T> {
    version: i64,
    key: K,
    taken: Vec<Queued<T>>,
}

/// The elected manager's task service.
pub struct ManagerService<K, T> {
    queue: TaskQueue<K, T>,
    in_flight: Option<InFlight<K, T>>,
    leading: bool,
    new_uuid: Box<dyn FnMut() -> String + Send>,
}

impl<K: Hash + Eq + Clone, T> ManagerService<K, T> {
    /// A service over a queue of at most `limit` tasks, not leading yet;
    /// `new_uuid` draws each published state's UUID.
    pub fn new(limit: usize, new_uuid: Box<dyn FnMut() -> String + Send>) -> Self {
        Self {
            queue: TaskQueue::new(limit),
            in_flight: None,
            leading: false,
            new_uuid,
        }
    }

    /// Whether this node runs tasks as the elected manager.
    pub fn is_leading(&self) -> bool {
        self.leading
    }

    /// Whether a publication is in flight.
    pub fn is_publishing(&self) -> bool {
        self.in_flight.is_some()
    }

    /// The node was elected: tasks run from now on.
    pub fn became_leader(&mut self) {
        self.leading = true;
    }

    /// The node is no longer the manager. Every queued task fails
    /// `NotClusterManager`, so its sender retries with the next manager;
    /// a publication in flight still ends through [`Self::published`].
    pub fn stepped_down(&mut self) -> Vec<(Queued<T>, TaskFailure)> {
        self.leading = false;
        self.queue
            .drain()
            .into_iter()
            .map(|task| (task, TaskFailure::NotClusterManager))
            .collect()
    }

    /// Queues tasks (`submitStateUpdateTasks`).
    ///
    /// # Errors
    ///
    /// As [`TaskQueue::submit`].
    pub fn submit(
        &mut self,
        key: K,
        priority: Priority,
        source: &str,
        tasks: Vec<T>,
        now_ms: u64,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<TaskId>, SubmitError> {
        self.queue
            .submit(key, priority, source, tasks, now_ms, timeout_ms)
    }

    /// How many tasks are queued.
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Whether `tasks` more tasks fit in the queue, so a submission of
    /// them is not refused as full.
    pub fn has_room(&self, tasks: usize) -> bool {
        self.queue.has_room(tasks)
    }

    /// Tasks whose time-out passed, failed `TimedOut`.
    pub fn expire(&mut self, now_ms: u64) -> Vec<(Queued<T>, TaskFailure)> {
        self.queue
            .expire(now_ms)
            .into_iter()
            .map(|task| {
                let timeout_ms = task.timeout_ms.unwrap_or_default();
                (task, TaskFailure::TimedOut { timeout_ms })
            })
            .collect()
    }

    /// `pendingTasks()`.
    pub fn pending(&self, now_ms: u64) -> Vec<PendingTask> {
        self.queue.pending(now_ms)
    }

    /// The count of [`ManagerService::pending`] and the longest wait of a
    /// task not yet executing, in milliseconds.
    pub fn load(&self, now_ms: u64) -> (usize, u64) {
        self.queue.load(now_ms)
    }

    /// When the next queued time-out falls, for the host's timer.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.queue.next_deadline_ms()
    }

    /// Runs the next batch at `now_ms` over `state`, the last committed
    /// state, unless a publication is in flight. Not leading, the batch
    /// fails `NotClusterManager` (`onNoLongerClusterManager`).
    pub fn run_next(
        &mut self,
        state: &ClusterState,
        executors: &mut dyn TaskExecutors<K, T>,
        now_ms: u64,
    ) -> Step<T> {
        if self.in_flight.is_some() {
            return Step::Idle;
        }
        let Some(Batch { key, tasks, .. }) = self.queue.next_batch(now_ms) else {
            return Step::Idle;
        };
        if !self.leading {
            self.queue.finished();
            return Step::Done(
                tasks
                    .into_iter()
                    .map(|task| (task, Err(TaskFailure::NotClusterManager)))
                    .collect(),
            );
        }
        let result = executors.execute(&key, state, &tasks);
        let mut outcomes = result.outcomes.into_iter();
        let tasks: Vec<_> = tasks
            .into_iter()
            .map(|task| {
                let outcome = outcomes.next().unwrap_or_else(|| {
                    Err(TaskFailure::Refused(
                        "the executor gave no outcome for this task".to_owned(),
                    ))
                });
                (task, outcome)
            })
            .collect();
        let Some(next) = result.state else {
            self.queue.finished();
            return Step::Done(tasks);
        };
        let patched = self.patch_versions(next);
        let mut taken = Vec::new();
        let mut refused = Vec::new();
        for (task, outcome) in tasks {
            match outcome {
                Ok(()) => taken.push(task),
                Err(failure) => refused.push((task, failure)),
            }
        }
        self.in_flight = Some(InFlight {
            version: patched.version,
            key,
            taken,
        });
        Step::Publish {
            state: Box::new(patched),
            refused,
        }
    }

    /// The publication of the state at `version` ended: committed
    /// (`Ok`), or failed with the reason (`publishingFailed`, which fails
    /// only the tasks the executor took). A report for another version
    /// returns nothing.
    pub fn published(
        &mut self,
        version: i64,
        result: Result<(), String>,
    ) -> Option<Published<K, T>> {
        if self.in_flight.as_ref().map(|f| f.version) != Some(version) {
            return None;
        }
        let flight = self.in_flight.take()?;
        self.queue.finished();
        let outcomes = flight
            .taken
            .into_iter()
            .map(|task| {
                let outcome = match &result {
                    Ok(()) => Ok(()),
                    Err(reason) => Err(TaskFailure::FailedToCommit(reason.clone())),
                };
                (task, outcome)
            })
            .collect();
        Some(Published {
            key: flight.key,
            outcomes,
        })
    }

    /// `patchVersions`: the state's version moves on by one with a fresh
    /// UUID; the routing table's and the metadata's versions move on when
    /// they changed.
    fn patch_versions(&mut self, next: NextState) -> ClusterState {
        let NextState {
            mut state,
            routing_changed,
            metadata_changed,
        } = next;
        state.version = state.version.saturating_add(1);
        state.state_uuid = (self.new_uuid)();
        if routing_changed {
            state.routing_table.version = state.routing_table.version.saturating_add(1);
        }
        if metadata_changed {
            state.metadata.version = state.metadata.version.saturating_add(1);
        }
        state
    }
}
