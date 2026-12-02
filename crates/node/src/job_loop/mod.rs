//! The one loop and pool that run due scheduled work on a node.

mod kind;
#[cfg(test)]
mod kind_tests;
#[cfg(feature = "writer")]
mod placement;
#[cfg(test)]
#[cfg(feature = "writer")]
mod placement_tests;
mod pool;
#[cfg(test)]
mod pool_tests;

pub use kind::{Driver, JobKind, RunTask, RunTasks};
#[cfg(feature = "writer")]
pub use placement::{shard_nodes, shards_of};
pub use pool::{Pool, Submitted, Work};
