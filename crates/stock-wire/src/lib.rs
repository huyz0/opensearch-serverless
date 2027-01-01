//! Stock OpenSearch's shard-level and nodes-level transport messages at
//! wire 3.10.0.
//!
//! A Rust node in a stock cluster takes and sends these to Java nodes (ADR
//! 0218). Each module decodes and encodes one family's request and
//! response bodies, the part after the transport frame's variable header,
//! byte for byte as the Java's `StreamInput` constructors and `writeTo` do.
//! What is not ported is refused by name ([`Error::Unsupported`]).

pub mod actions;
pub mod aggs;
pub mod bulk;
pub mod cluster_health;
pub mod cluster_shard;
pub mod cluster_state;
pub mod cluster_tasks;
pub mod common;
pub mod document;
pub mod error;
pub mod exception;
pub mod format;
pub mod gateway;
pub mod generic;
pub mod get;
pub mod index_delete;
pub mod index_settings;
pub mod mapping;
pub mod nodes;
pub mod recovery;
pub mod replication;
pub mod search;
pub mod shard;
pub mod stats;

pub use document::DocumentField;
pub use error::Error;
pub use format::DocValueFormat;
pub use generic::GenericValue;
