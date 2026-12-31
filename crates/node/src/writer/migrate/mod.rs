//! Online index migration (ADR 0220): a hybrid index, or the subset of it
//! a query names, copied into another index while writes go on, then the
//! aliases moved. Each source shard's worker runs on that shard's writer.

pub mod bucket;
mod bucket_read;
pub mod count;
mod divert;
pub mod follow;
pub(super) mod followed;
pub mod guard;
pub(crate) mod moving;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub mod moving_ask;
pub mod nudge;
pub mod plan;
pub mod record;
pub mod run;
pub mod seal;
pub mod settings;
pub mod shard;
pub mod sink;
pub mod subset;
pub mod sweep;
