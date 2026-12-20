//! The state role on a node ([ADR 0904]): a group's replica behind two
//! transport actions, driven by one thread, and a client that reaches the
//! group through the same actions as a [`StateStore`].
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md
//! [`StateStore`]: oss_blob::state::StateStore

mod address_book;
mod admin;
mod backend;
mod backup;
mod children;
mod client;
mod desired;
mod groups;
mod handlers;
mod health;
mod link;
mod members_driver;
mod node_groups;
mod placement;
mod places;
mod platform;
mod pool;
mod pool_admin;
mod process_gate;
mod reconcile;
mod restore;
mod roster;
mod service;
pub mod settings;
mod split_rate;
mod splitter;
mod stamped;
mod supervise;
mod watchdog;

pub use address_book::{AddressBook, CONFIRMED_FOR, REFUSED_FOR};
pub use admin::{AdminError, StateAdmin};
pub use backend::{
    BOOT_GROUP, FIRST_RANGE, LeaseView, group_backend, group_store, lease_view, transport_link,
};
pub use backup::{
    Backup, BackupHandler, Exporter, ExporterSlot, Remote, Round, Runner, Target as BackupTarget,
    backup_on,
};
pub use children::{ChildSettings, ChildStarter, SplitSink, marker_of, write_marker};
pub use client::{ClientSettings, Group, GroupClient};
pub use desired::{DESIRED_KEY, encode as encode_desired, parse as parse_desired};
pub use groups::{GroupEntry, GroupSet};
pub use handlers::{CallHandler, Members, ReplicaHandler, ServiceSlot};
pub use health::{Health, Reading};
pub use link::{LeaseOf, LinkError, Peer, PeerProcess, ReplicaOutbound, TransportLink};
pub use members_driver::{MemberDriver, MemberSettings, plan};
pub use node_groups::NodeGroups;
pub use platform::{Platform, Stable};
pub use process_gate::ProcessGate;
pub use reconcile::{Roots, RootsOver};
pub use restore::{Restored, restore, restored_marker};
pub use roster::Roster;
pub use service::{Outbound, Service, ServiceSettings, SnapshotPool, Status};
pub use splitter::{SplitSettings, Splitter, should_split};
pub use stamped::{DiskClock, watched};
pub use watchdog::Watchdog;

#[cfg(test)]
mod tests;
