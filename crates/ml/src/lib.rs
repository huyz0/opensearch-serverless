//! ML Commons, natively: what the registry needs from `lucene-ml`.
//!
//! Today that is the connector credential cipher; the remote and local model
//! runners join it in later slices.

pub mod agent;
pub mod algorithm;
pub mod chat;
pub mod connector;
pub mod container;
pub mod credentials;
pub mod flow;
pub mod local;
pub mod mcp;
pub mod memory;
pub mod plan;
pub mod predict;
pub mod torch;
pub mod torch_proto;
