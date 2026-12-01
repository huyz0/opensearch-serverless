//! The client of out-of-process plugins over gRPC
//! ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md)):
//! one worker thread and one connection per plugin, started by the first call.

mod call;
mod client;
mod plugin;
pub mod wire;

pub use client::GrpcClient;
pub use plugin::GrpcPlugin;
