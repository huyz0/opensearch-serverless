//! Stock OpenSearch's `ClusterState` and its Java wire codec at 3.10.0,
//! sans-IO ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)).
//!
//! A Rust node in a stock cluster decodes the state the Java cluster
//! manager sends on join and publishes after, in full or as a diff, applies
//! diffs, and writes states back byte for byte. Customs, the named values
//! plugins and features add, are decoded through a [`CustomRegistry`] that
//! [`customs::registry`] fills; one no codec decodes refuses the state by
//! its name.

pub mod between;
pub mod blocks;
pub mod ctx;
pub mod custom;
pub mod customs;
pub mod diff;
pub mod error;
pub mod map;
pub mod metadata;
pub mod nodes;
pub mod resolve;
pub mod routing;
pub mod state;
pub mod view;
pub mod wire;

pub use ctx::WireCtx;
pub use custom::{
    CompleteCustomDiff, Custom, CustomCodec, CustomDiff, CustomRegistry, CustomScope,
};
pub use diff::{CompleteDiff, MapDiff, MapDiffCodec};
pub use error::StateError;
pub use map::{Map, Set};
pub use metadata::{Metadata, MetadataDiff};
pub use nodes::DiscoveryNodes;
pub use routing::{RoutingTable, RoutingTableDiff};
pub use state::{ClusterState, ClusterStateDiff};
pub use wire::generic::GenericValue;
pub use wire::settings::{SettingValue, Settings};
