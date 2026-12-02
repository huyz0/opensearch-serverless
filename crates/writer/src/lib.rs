//! The indexing role: makes writes durable and publishes segments.
//!
//! A writer appends acknowledged writes to its node's single write log (one
//! log per node, never per shard), fenced so a paused or replaced writer
//! cannot overwrite a successor. It builds segments, uploads each as one
//! immutable blob, and carries commit metadata inside uploads it already
//! makes rather than in extra PUTs.

pub mod admission;
pub mod boot_clock;
pub mod bucket;
pub mod bulk;
pub mod index;
pub mod indexing_memory;
pub mod log;
pub mod log_commit;
pub mod mapping_growth;
pub mod pack;
pub mod publish;
pub mod split;
pub mod takeover;

pub use oss_doc::{document, fast, lucene, mapping};
