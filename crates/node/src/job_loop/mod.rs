//! The one loop and pool that run due scheduled work on a node.

mod pool;
#[cfg(test)]
mod pool_tests;

pub use pool::{Pool, Submitted, Work};
