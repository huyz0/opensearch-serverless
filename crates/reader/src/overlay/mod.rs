//! A shard's overlay: the search crate's overlay, and the sources a reader
//! builds one from, which read the writer's log records and its pushed
//! commit stages.

pub use oss_search::overlay::*;

mod source;

pub use source::{
    CommitAccess, ExtensionRefusal, OverlaySource, Ready, build_ready, build_ready_defined,
    build_ready_for_index, build_ready_with,
};
