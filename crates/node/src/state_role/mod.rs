//! The state role on a node ([ADR 0904]): a group's replica behind two
//! transport actions, driven by one thread, and a client that reaches the
//! group through the same actions as a [`StateStore`].
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md
//! [`StateStore`]: oss_blob::state::StateStore

mod client;
mod handlers;
mod link;
mod service;
pub mod settings;

pub use client::{ClientSettings, Group, GroupClient};
pub use handlers::{CallHandler, Members, ReplicaHandler, ServiceSlot};
pub use link::{LeaseOf, LinkError, Peer, PeerProcess, ReplicaOutbound, TransportLink};
pub use service::{Outbound, Service, ServiceSettings, Status};

#[cfg(test)]
mod tests;
