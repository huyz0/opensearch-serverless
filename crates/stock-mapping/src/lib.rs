//! Stock OpenSearch's mapping merge, so a Rust cluster manager answers a
//! put mapping (a data node's dynamic `auto_put`, or an explicit put) with
//! the mapping bytes Java's would publish.
//!
//! Ported from 3.10.0's `MetadataMappingService.PutMappingExecutor` and
//! `MapperService.merge` with `MAPPING_UPDATE`: the type parsers, the
//! merges and `toXContent` of the root object, objects, nested objects,
//! the metadata fields and the leaf field types listed in `types`. Dynamic
//! templates are carried, never evaluated. Anything else is refused by
//! name as a [`Kind::Unsupported`] failure rather than guessed, since the
//! request comes from a Java node that knows it.

mod ctx;
mod error;
mod field;
mod java_hash;
mod mapping;
mod metadata;
mod node;
mod object;
mod param;
mod root;
mod service;
mod types;
mod validate;
mod write;

pub use ctx::{IndexContext, Limits};
pub use error::{Failure, Kind, Result};
pub use mapping::SINGLE_MAPPING_NAME;
pub use service::{Applied, put_mapping};

#[cfg(test)]
mod recorded_tests;
