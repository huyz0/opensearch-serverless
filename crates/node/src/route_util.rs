//! Shared utilities for REST routes.

pub(crate) mod descriptor_reads;

#[cfg(feature = "writer")]
mod writer;
#[cfg(feature = "writer")]
pub(crate) use writer::*;
