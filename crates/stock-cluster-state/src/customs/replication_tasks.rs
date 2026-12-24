//! The persistent task params and states a 3.10.0 bundle registers: cross-
//! cluster replication's index, shard and auto-follow tasks. Any other
//! name is refused, named.
//!
//! Ported from huyz0/cross-cluster-replication at its 3.10.0 release,
//! `src/main/kotlin/org/opensearch/replication/task/`: `shard/ShardReplicationParams.kt`,
//! `index/IndexReplicationParams.kt`, `autofollow/AutoFollowParams.kt`,
//! `index/IndexReplicationState.kt`, `shard/ShardReplicationState.kt` and
//! `ReplicationState.kt`.

use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output};

use super::common::{Index, ShardId};
use super::tasks::{PersistentTask, TASK_MIN};
use crate::error::StateError;
use crate::map::Map;

/// `ShardReplicationExecutor.TASK_NAME`.
pub const SHARD_REPLICATION: &str = "cluster:indices/shards/replication";
/// `IndexReplicationExecutor.TASK_NAME`.
pub const INDEX_REPLICATION: &str = "cluster:indices/admin/replication";
/// `AutoFollowExecutor.TASK_NAME`.
pub const AUTO_FOLLOW: &str = "cluster:admin/plugins/replication/autofollow";

/// `ReplicationState` ordinals, as `writeEnum` writes them.
mod ordinal {
    pub const INIT: i32 = 0;
    pub const RESTORING: i32 = 1;
    pub const INIT_FOLLOW: i32 = 2;
    pub const FOLLOWING: i32 = 3;
    pub const MONITORING: i32 = 4;
    pub const FAILED: i32 = 5;
    pub const COMPLETED: i32 = 6;
}

/// A persistent task's params, by their writeable name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskParams {
    /// `ShardReplicationParams`.
    ShardReplication {
        /// The leader cluster's alias.
        leader_alias: String,
        /// The leader's shard.
        leader_shard: ShardId,
        /// The follower's shard.
        follower_shard: ShardId,
    },
    /// `IndexReplicationParams`.
    IndexReplication {
        /// The leader cluster's alias.
        leader_alias: String,
        /// The leader's index.
        leader_index: Index,
        /// The follower index's name.
        follower_index: String,
    },
    /// `AutoFollowParams`.
    AutoFollow {
        /// The leader cluster.
        leader_cluster: String,
        /// The auto-follow pattern's name.
        pattern: String,
    },
}

impl TaskParams {
    /// Reads params by name (`readNamedWriteable(PersistentTaskParams)`).
    ///
    /// # Errors
    ///
    /// As the stream reads; unsupported for a name no codec reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let name = input.string("a task's params name")?;
        match name.as_str() {
            SHARD_REPLICATION => Ok(Self::ShardReplication {
                leader_alias: input.string("a leader alias")?,
                leader_shard: ShardId::read(input)?,
                follower_shard: ShardId::read(input)?,
            }),
            INDEX_REPLICATION => Ok(Self::IndexReplication {
                leader_alias: input.string("a leader alias")?,
                leader_index: Index::read(input)?,
                follower_index: input.string("a follower index")?,
            }),
            AUTO_FOLLOW => Ok(Self::AutoFollow {
                leader_cluster: input.string("a leader cluster")?,
                pattern: input.string("an auto-follow pattern")?,
            }),
            _ => Err(StateError::unsupported("a persistent task's params", name)),
        }
    }

    /// Writes its name, then its fields.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        match self {
            Self::ShardReplication {
                leader_alias,
                leader_shard,
                follower_shard,
            } => {
                out.string(SHARD_REPLICATION)?;
                out.string(leader_alias)?;
                leader_shard.write(out)?;
                follower_shard.write(out)
            }
            Self::IndexReplication {
                leader_alias,
                leader_index,
                follower_index,
            } => {
                out.string(INDEX_REPLICATION)?;
                out.string(leader_alias)?;
                leader_index.write(out)?;
                Ok(out.string(follower_index)?)
            }
            Self::AutoFollow {
                leader_cluster,
                pattern,
            } => {
                out.string(AUTO_FOLLOW)?;
                out.string(leader_cluster)?;
                Ok(out.string(pattern)?)
            }
        }
    }
}

/// A failure as `writeException` wrote it, kept as its bytes so it writes
/// back as read; `summary` is what could be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFailure {
    /// The bytes, from the presence flag on.
    pub bytes: Vec<u8>,
    /// The exception, when one was written.
    pub summary: Option<RemoteException>,
}

impl RawFailure {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let rest = input.rest();
        let start = input.position();
        let summary = RemoteException::read(input)?;
        if let Some(summary) = summary.as_ref().filter(|s| !s.complete) {
            return Err(StateError::unsupported(
                "a shard replication failure",
                format_args!("{:?}", summary.kind),
            ));
        }
        let len = input.position().saturating_sub(start);
        // The reader consumed `len` bytes of `rest`, so they are all there.
        let bytes = rest.get(..len).unwrap_or(rest);
        // ALLOC: the failure's own bytes, at most the input.
        Ok(Self {
            bytes: bytes.to_vec(),
            summary,
        })
    }
}

/// The state of a shard's replication task (`ShardReplicationState`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShardReplicationState {
    /// `FOLLOWING`.
    Following,
    /// `COMPLETED`.
    Completed,
    /// `FAILED`, with its exception.
    Failed(RawFailure),
}

/// The state of an index's replication task (`IndexReplicationState`).
#[derive(Debug, Clone, PartialEq)]
pub enum IndexReplicationState {
    /// `INIT`, `RESTORING`, `INIT_FOLLOW`, `COMPLETED` or `MONITORING`: the
    /// ordinal alone.
    Plain(i32),
    /// `FOLLOWING`, with its shards' tasks.
    Following(Map<ShardId, PersistentTask>),
    /// `FAILED`, with the failed shards' tasks and the error.
    Failed {
        /// The failed shards' tasks.
        shards: Map<ShardId, PersistentTask>,
        /// The error message.
        error: String,
    },
}

/// A persistent task's state, by its writeable name.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskState {
    /// An index replication task's state.
    IndexReplication(IndexReplicationState),
    /// A shard replication task's state.
    ShardReplication(ShardReplicationState),
}

fn read_shard_tasks(
    input: &mut Input<'_>,
    depth: usize,
) -> Result<Map<ShardId, PersistentTask>, StateError> {
    // A shard id is at least two strings and a vint.
    let count = input.count(TASK_MIN.saturating_add(3), "a replication's shard tasks")?;
    let mut tasks = Map::new();
    for _ in 0..count {
        let shard = ShardId::read(input)?;
        let task = PersistentTask::read(input, depth.saturating_add(1))?;
        // Stricter than Java's readMap, where the last of a repeated key wins.
        if tasks.get(&shard).is_some() {
            return Err(StateError::malformed(
                "a replication's shard tasks",
                "a key appears twice",
            ));
        }
        tasks.insert(shard, task);
    }
    Ok(tasks)
}

fn write_shard_tasks(
    out: &mut Output<'_>,
    tasks: &Map<ShardId, PersistentTask>,
) -> Result<(), StateError> {
    out.count(tasks.len())?;
    for (shard, task) in tasks.iter() {
        shard.write(out)?;
        task.write(out)?;
    }
    Ok(())
}

impl TaskState {
    /// Reads a state by name (`readNamedWriteable(PersistentTaskState)`),
    /// inside a task `depth` deep.
    ///
    /// # Errors
    ///
    /// As the stream reads; unsupported for a name no codec reads or a
    /// state its task cannot be in.
    pub fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, StateError> {
        let name = input.string("a task's state name")?;
        // The name is checked before the ordinal is read, so an unknown state
        // is refused by name whatever follows it.
        if name != INDEX_REPLICATION && name != SHARD_REPLICATION {
            return Err(StateError::unsupported("a persistent task's state", name));
        }
        let state = input.vint("a replication state")?;
        if name == INDEX_REPLICATION {
            Ok(Self::IndexReplication(match state {
                ordinal::FOLLOWING => {
                    IndexReplicationState::Following(read_shard_tasks(input, depth)?)
                }
                ordinal::FAILED => IndexReplicationState::Failed {
                    shards: read_shard_tasks(input, depth)?,
                    error: input.string("a replication's error")?,
                },
                ordinal::INIT
                | ordinal::RESTORING
                | ordinal::INIT_FOLLOW
                | ordinal::MONITORING
                | ordinal::COMPLETED => IndexReplicationState::Plain(state),
                _ => {
                    return Err(StateError::malformed(
                        "a replication state",
                        "no replication state has this ordinal",
                    ));
                }
            }))
        } else {
            Ok(Self::ShardReplication(match state {
                ordinal::FOLLOWING => ShardReplicationState::Following,
                ordinal::COMPLETED => ShardReplicationState::Completed,
                ordinal::FAILED => ShardReplicationState::Failed(RawFailure::read(input)?),
                _ => {
                    return Err(StateError::malformed(
                        "a shard replication state",
                        "a shard task is never in this state",
                    ));
                }
            }))
        }
    }

    /// Writes its name, then its fields.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        match self {
            Self::IndexReplication(state) => {
                out.string(INDEX_REPLICATION)?;
                match state {
                    IndexReplicationState::Plain(ordinal) => Ok(out.vint(*ordinal)?),
                    IndexReplicationState::Following(tasks) => {
                        out.vint(ordinal::FOLLOWING)?;
                        write_shard_tasks(out, tasks)
                    }
                    IndexReplicationState::Failed { shards, error } => {
                        out.vint(ordinal::FAILED)?;
                        write_shard_tasks(out, shards)?;
                        Ok(out.string(error)?)
                    }
                }
            }
            Self::ShardReplication(state) => {
                out.string(SHARD_REPLICATION)?;
                match state {
                    ShardReplicationState::Following => Ok(out.vint(ordinal::FOLLOWING)?),
                    ShardReplicationState::Completed => Ok(out.vint(ordinal::COMPLETED)?),
                    ShardReplicationState::Failed(failure) => {
                        out.vint(ordinal::FAILED)?;
                        Ok(out.bytes(&failure.bytes)?)
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(write: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
        let mut buf = Vec::new();
        write(&mut Output::new(&mut buf, 1 << 16));
        buf
    }

    #[test]
    fn params_and_states_no_codec_reads_are_refused_by_name() {
        let params = bytes(|o| o.string("cluster:other/task").unwrap());
        assert_eq!(
            TaskParams::read(&mut Input::new(&params)),
            Err(StateError::Unsupported {
                what: "a persistent task's params",
                detail: "cluster:other/task".to_owned()
            })
        );
        let state = bytes(|o| {
            o.string("cluster:other/task").unwrap();
            o.vint(0).unwrap();
        });
        assert!(matches!(
            TaskState::read(&mut Input::new(&state), 0),
            Err(StateError::Unsupported { detail, .. }) if detail == "cluster:other/task"
        ));
        // Refused by name even when no ordinal follows it.
        let state = bytes(|o| o.string("cluster:other/task").unwrap());
        assert!(matches!(
            TaskState::read(&mut Input::new(&state), 0),
            Err(StateError::Unsupported { detail, .. }) if detail == "cluster:other/task"
        ));
    }

    #[test]
    fn states_a_task_cannot_be_in_are_refused() {
        for (name, ordinal) in [
            (SHARD_REPLICATION, ordinal::INIT),
            (SHARD_REPLICATION, ordinal::MONITORING),
            (INDEX_REPLICATION, 7),
            (INDEX_REPLICATION, -1),
        ] {
            let state = bytes(|o| {
                o.string(name).unwrap();
                o.vint(ordinal).unwrap();
            });
            assert!(
                matches!(
                    TaskState::read(&mut Input::new(&state), 0),
                    Err(StateError::Wire(_))
                ),
                "{name} {ordinal}"
            );
        }
    }

    #[test]
    fn plain_states_round_trip_and_tasks_nested_too_deep_are_refused() {
        for ordinal in [
            ordinal::INIT,
            ordinal::RESTORING,
            ordinal::INIT_FOLLOW,
            ordinal::MONITORING,
            ordinal::COMPLETED,
        ] {
            let state = TaskState::IndexReplication(IndexReplicationState::Plain(ordinal));
            let written = bytes(|o| state.write(o).unwrap());
            assert_eq!(
                TaskState::read(&mut Input::new(&written), 0).unwrap(),
                state
            );
        }
        let completed = TaskState::ShardReplication(ShardReplicationState::Completed);
        let written = bytes(|o| completed.write(o).unwrap());
        assert_eq!(
            TaskState::read(&mut Input::new(&written), 0).unwrap(),
            completed
        );

        // An index state whose shard task names an index state again decodes
        // below the depth limit and is refused, not recursed into, at it.
        let below = nested(super::super::tasks::MAX_TASK_DEPTH - 1);
        let written = bytes(|o| below.write(o).unwrap());
        assert_eq!(
            TaskState::read(&mut Input::new(&written), 0).unwrap(),
            below
        );
        let at = nested(super::super::tasks::MAX_TASK_DEPTH);
        let written = bytes(|o| at.write(o).unwrap());
        let refused = TaskState::read(&mut Input::new(&written), 0).unwrap_err();
        assert!(refused.to_string().contains("nest too deep"), "{refused}");
    }

    /// An index state holding a shard task `levels` deep.
    fn nested(levels: usize) -> TaskState {
        let shard = ShardId {
            index: Index {
                name: "i".to_owned(),
                uuid: "u".to_owned(),
            },
            id: 0,
        };
        let mut state = TaskState::IndexReplication(IndexReplicationState::Plain(ordinal::INIT));
        for _ in 0..levels {
            let task = PersistentTask {
                id: "t".to_owned(),
                allocation_id: 1,
                task_name: INDEX_REPLICATION.to_owned(),
                params: TaskParams::AutoFollow {
                    leader_cluster: "l".to_owned(),
                    pattern: "p".to_owned(),
                },
                state: Some(state),
                executor_node: None,
                explanation: String::new(),
                allocation_id_on_last_status_update: Some(2),
            };
            state = TaskState::IndexReplication(IndexReplicationState::Following(
                [(shard.clone(), task)].into_iter().collect(),
            ));
        }
        state
    }

    #[test]
    fn a_shard_listed_twice_is_refused() {
        let shard = ShardId {
            index: Index {
                name: "i".to_owned(),
                uuid: "u".to_owned(),
            },
            id: 0,
        };
        let task = PersistentTask {
            id: "t".to_owned(),
            allocation_id: 1,
            task_name: SHARD_REPLICATION.to_owned(),
            params: TaskParams::AutoFollow {
                leader_cluster: "l".to_owned(),
                pattern: "p".to_owned(),
            },
            state: None,
            executor_node: None,
            explanation: String::new(),
            allocation_id_on_last_status_update: None,
        };
        let written = bytes(|o| {
            o.string(INDEX_REPLICATION).unwrap();
            o.vint(ordinal::FOLLOWING).unwrap();
            o.count(2).unwrap();
            for _ in 0..2 {
                shard.write(o).unwrap();
                task.write(o).unwrap();
            }
        });
        assert!(matches!(
            TaskState::read(&mut Input::new(&written), 0),
            Err(StateError::Wire(_))
        ));
    }
}
