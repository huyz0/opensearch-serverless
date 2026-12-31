//! `cluster:monitor/task`: a node asks the elected cluster manager for its
//! queue of cluster-state tasks, as `GET _cluster/pending_tasks` does
//! through a Java node without `local=true`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/tasks/PendingClusterTasksRequest.java`,
//! `PendingClusterTasksResponse.java` and
//! `server/src/main/java/org/opensearch/cluster/service/PendingClusterTask.java`
//! at 3.10.0. Every peer this crate talks to is at 3.10.0, so the time in
//! execution added at 3.1.0 is always on the wire.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::TimeValue;
use crate::search::wire::{read_text, write_text};

/// The action names.
pub mod actions {
    /// `PendingClusterTasksAction.NAME`.
    pub const PENDING: &str = "cluster:monitor/task";
}

/// The most tasks read in one message.
pub const MAX_TASKS: usize = 1 << 20;

/// `cluster:monitor/task`'s request: only its `ClusterManagerNodeReadRequest`
/// fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClusterTasksRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager.
    pub cluster_manager_timeout: TimeValue,
    /// Whether the receiving node answers from its own queue.
    pub local: bool,
}

impl PendingClusterTasksRequest {
    const WHAT: &'static str = "a pending cluster tasks request";

    /// `PendingClusterTasksRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let local = input.bool(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            local,
        })
    }

    /// `PendingClusterTasksRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.cluster_manager_timeout.write(out)?;
        out.bool(self.local)?;
        Ok(())
    }
}

/// `PendingClusterTask`: one run in the manager's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClusterTask {
    /// Its place in submission order.
    pub insert_order: u64,
    /// `Priority`'s byte, 0 `IMMEDIATE` to 5 `LANGUID`.
    pub priority: u8,
    /// Its source.
    pub source: String,
    /// Milliseconds since it was submitted.
    pub time_in_queue: i64,
    /// Whether it is the batch being executed.
    pub executing: bool,
    /// Milliseconds since it started executing; 0 while it waits.
    pub time_in_execution: i64,
}

impl PendingClusterTask {
    const WHAT: &'static str = "a pending cluster task";

    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let insert_order = u64::try_from(input.vlong(Self::WHAT)?)
            .map_err(|_| Error::malformed(Self::WHAT, "an insert order is not negative"))?;
        let priority = input.byte(Self::WHAT)?;
        if priority > 5 {
            return Err(Error::malformed(Self::WHAT, "a priority is 0 to 5"));
        }
        let source = read_text(input, Self::WHAT)?;
        let time_in_queue = input.long(Self::WHAT)?;
        let executing = input.bool(Self::WHAT)?;
        let time_in_execution = input.long(Self::WHAT)?;
        Ok(Self {
            insert_order,
            priority,
            source,
            time_in_queue,
            executing,
            time_in_execution,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(i64::try_from(self.insert_order).unwrap_or(i64::MAX))?;
        out.byte(self.priority)?;
        write_text(out, &self.source)?;
        out.long(self.time_in_queue)?;
        out.bool(self.executing)?;
        out.long(self.time_in_execution)?;
        Ok(())
    }
}

/// `cluster:monitor/task`'s response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClusterTasksResponse {
    /// The queue, in the manager's order.
    pub tasks: Vec<PendingClusterTask>,
}

impl PendingClusterTasksResponse {
    const WHAT: &'static str = "a pending cluster tasks response";

    /// `PendingClusterTasksResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; more than [`MAX_TASKS`]; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        // Each task is at least a vlong, a byte, an empty text, two longs
        // and a bool: 23 bytes.
        let count = input.count(23, Self::WHAT)?;
        if count > MAX_TASKS {
            return Err(Error::malformed(Self::WHAT, "too many tasks"));
        }
        // ALLOC: at most MAX_TASKS tasks, each read from the bounded frame.
        let mut tasks = Vec::with_capacity(count);
        for _ in 0..count {
            tasks.push(PendingClusterTask::read(input)?);
        }
        input.finish(Self::WHAT)?;
        Ok(Self { tasks })
    }

    /// `PendingClusterTasksResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.count(self.tasks.len())?;
        for task in &self.tasks {
            task.write(out)?;
        }
        Ok(())
    }
}
