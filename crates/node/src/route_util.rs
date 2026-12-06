//! Shared utilities for REST routes.

pub(crate) mod descriptor_reads;

#[cfg(any(feature = "writer", all(feature = "reader", feature = "coordinator")))]
pub(crate) mod descriptor_visibility;

#[cfg(feature = "writer")]
pub(crate) mod index_catalog;

#[cfg(feature = "writer")]
mod writer;
#[cfg(feature = "writer")]
pub(crate) use writer::*;
