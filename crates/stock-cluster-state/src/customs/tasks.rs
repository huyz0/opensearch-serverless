//! `persistent_tasks`: tasks the cluster manager keeps assigned to nodes.
//! Each task's params and state are named writeables with no length, so a
//! task whose params or state no codec here reads refuses the state, by
//! that name.
//!
//! Ported from `server/src/main/java/org/opensearch/persistent/PersistentTasksCustomMetadata.java`
//! (`PersistentTask`, `Assignment`) at 3.10.0. The params and states a
//! 3.10.0 bundle registers are cross-cluster replication's, in
//! [`super::replication_tasks`].

use oss_transport::stream::{Input, Output};

use super::common::{read_string_map, write_string_map};
use super::replication_tasks::{TaskParams, TaskState};
use super::value::Value;
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;

/// How deep tasks may nest: a replication state carries the tasks of its
/// shards, whose states could name another index state. Java's own
/// nesting is two deep.
pub const MAX_TASK_DEPTH: usize = 4;

/// One persistent task (`PersistentTask`).
#[derive(Debug, Clone, PartialEq)]
pub struct PersistentTask {
    /// Its id.
    pub id: String,
    /// The allocation id, bumped on each reassignment.
    pub allocation_id: i64,
    /// The task's name.
    pub task_name: String,
    /// Its params.
    pub params: TaskParams,
    /// Its state, once the executor has reported one.
    pub state: Option<TaskState>,
    /// The node it is assigned to.
    pub executor_node: Option<String>,
    /// Why it is assigned there, or not.
    pub explanation: String,
    /// The allocation id of the last state update.
    pub allocation_id_on_last_status_update: Option<i64>,
}

/// An id, a long, a name, a params name, an absent state, an absent node,
/// an explanation and an absent long.
pub const TASK_MIN: usize = 15;

impl PersistentTask {
    /// Reads one, `depth` tasks deep.
    ///
    /// # Errors
    ///
    /// As the stream reads; unsupported for params or a state no codec
    /// reads, named; malformed past [`MAX_TASK_DEPTH`].
    pub fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, StateError> {
        if depth >= MAX_TASK_DEPTH {
            return Err(StateError::malformed(
                "a persistent task",
                "tasks nest too deep",
            ));
        }
        let id = input.string("a task's id")?;
        let allocation_id = input.long("a task's allocation id")?;
        let task_name = input.string("a task's name")?;
        let params = TaskParams::read(input)?;
        let state = if input.bool("a task's state")? {
            Some(TaskState::read(input, depth)?)
        } else {
            None
        };
        Ok(Self {
            id,
            allocation_id,
            task_name,
            params,
            state,
            executor_node: input.optional_string("a task's executor node")?,
            explanation: input.string("a task's assignment explanation")?,
            allocation_id_on_last_status_update: if input.bool("a task's last update")? {
                Some(input.long("a task's last update")?)
            } else {
                None
            },
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.id)?;
        out.long(self.allocation_id)?;
        out.string(&self.task_name)?;
        self.params.write(out)?;
        match &self.state {
            None => out.bool(false)?,
            Some(state) => {
                out.bool(true)?;
                state.write(out)?;
            }
        }
        out.optional_string(self.executor_node.as_deref())?;
        out.string(&self.explanation)?;
        match self.allocation_id_on_last_status_update {
            None => Ok(out.bool(false)?),
            Some(id) => {
                out.bool(true)?;
                Ok(out.long(id)?)
            }
        }
    }
}

/// `PersistentTasksCustomMetadata`: the tasks, by id.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PersistentTasks {
    /// The last allocation id handed out.
    pub last_allocation_id: i64,
    /// The tasks.
    pub tasks: Map<String, PersistentTask>,
}

impl Value for PersistentTasks {
    const NAME: &'static str = "persistent_tasks";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            last_allocation_id: input.long("the last allocation id")?,
            tasks: read_string_map(input, TASK_MIN, "persistent tasks", |i| {
                PersistentTask::read(i, 0)
            })?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        out.long(self.last_allocation_id)?;
        write_string_map(out, &self.tasks, |o, t| t.write(o))
    }
}
