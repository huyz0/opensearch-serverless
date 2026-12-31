//! The follower side of stock OpenSearch's Zen2 coordination, ported from
//! 3.10.0's `org.opensearch.cluster.coordination` and
//! `org.opensearch.discovery` for a node that is never
//! cluster-manager-eligible, so a Rust node can join a
//! stock cluster.
//!
//! Sans-IO: [`Follower`] is a state machine fed requests, call answers,
//! connection events and the time, and answering with [`Effect`]s. A
//! cluster state is opaque bytes here; an [`Applier`] reads the few fields
//! the follower's rules need. [`wire`] holds the messages' codecs, byte
//! for byte the Java's at 3.10.0; [`actions`] their names; [`settings`] the
//! stock settings with their defaults and bounds.
//!
//! A cluster-manager-eligible node votes through the same follower: its
//! [`Applier`] makes each term and accepted state durable before the
//! follower answers ([`Applier::store_term`]), the host restores them at
//! start ([`Follower::restore`]), and the follower answers pre-votes.
//!
//! Not built: anything only a cluster manager does (elections, pre-vote
//! rounds, publication quorums, the followers checker's sending side, the
//! lag detector) and remote publication.

pub mod actions;
pub mod applier;
mod follower;
pub mod settings;
pub mod state;
pub mod wire;

pub use applier::{Applier, StateSummary};
pub use follower::inbound::MAX_STATE_BYTES;
pub use follower::{
    CallFailure, CallId, Effect, Follower, Mode, RequestId, is_cluster_manager_eligible,
};
pub use settings::{CheckSettings, CoordinationSettings, Millis, SettingError, parse_time};
