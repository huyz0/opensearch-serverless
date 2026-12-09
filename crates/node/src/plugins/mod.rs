//! The plugin system's host side: the policy a deployer writes, the registry
//! of loaded plugins and the refusals that keep the rest serving
//! ([ADR 0080](../../../../docs/adr/0080-one-plugin-system-three-tiers.md)).

mod assemble;
pub mod builtin;
#[cfg(feature = "writer")]
mod cat_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod egress;
#[cfg(test)]
#[cfg(all(feature = "reader", feature = "writer"))]
#[path = "egress_tests.rs"]
mod egress_tests;
mod events;
#[cfg(feature = "plugins-grpc")]
mod grpc_load;
mod jobs;
#[cfg(test)]
#[path = "jobs_tests.rs"]
mod jobs_tests;
#[cfg(all(feature = "reader", feature = "writer"))]
mod membership;
#[cfg(feature = "plugins-native")]
mod native_load;
#[cfg(feature = "plugins-native")]
mod native_meter;
#[cfg(test)]
#[cfg(feature = "plugins-native")]
#[path = "native_optout_tests.rs"]
mod native_optout_tests;
mod policy;
mod policy_grpc;
mod registry;
mod routes;
#[cfg(all(feature = "reader", feature = "writer"))]
mod schedule;
#[cfg(all(feature = "reader", feature = "writer"))]
mod schedule_kind;
#[cfg(test)]
#[cfg(all(feature = "reader", feature = "writer"))]
#[path = "schedule_tests.rs"]
mod schedule_tests;
#[cfg(all(feature = "reader", feature = "writer"))]
mod search;
#[cfg(all(feature = "reader", feature = "writer"))]
mod search_guard;
#[cfg(test)]
#[cfg(all(feature = "reader", feature = "writer"))]
mod search_tests;
mod state;
#[cfg(test)]
mod state_tests;
mod status;
mod stuck;
#[cfg(test)]
mod tests;
#[cfg(all(feature = "reader", feature = "writer"))]
mod topic_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod topics;
#[cfg(test)]
#[cfg(all(feature = "reader", feature = "writer"))]
mod topics_tests;
#[cfg(feature = "extensions")]
mod wasm;
#[cfg(feature = "extensions")]
mod wasm_load;

#[cfg(feature = "plugins-native")]
pub use assemble::release_crash_markers;
#[cfg(feature = "writer")]
pub(crate) use assemble::{HostSinks, configured_modules, install_configured};
pub use assemble::{InstallError, STATUS_PATH, install};
#[cfg(feature = "writer")]
pub(crate) use cat_route::served_names;
#[cfg(feature = "writer")]
pub use cat_route::{CAT_PLUGINS_PATH, cat_routes};
#[cfg(all(feature = "reader", feature = "writer"))]
pub use egress::NodeEgress;
pub use events::{Counts, Dispatcher, QUEUE};
#[cfg(feature = "plugins-grpc")]
pub use grpc_load::{GRPC_CONNECTION_BYTES, load_grpc};
pub use jobs::PluginJobs;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use membership::PluginProvider;
#[cfg(feature = "plugins-native")]
pub use native_load::{NativeHost, load_guarded, load_libraries};
pub use policy::{Entry, Policy, PolicyError, PolicyTier};
pub use registry::{Plugin, Registry, State, Taken};
pub use routes::mount;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use schedule::PluginSchedules;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use schedule_kind::PluginJobKind;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use search::NodeSearch;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use search_guard::WholeIndexGuard;
pub use state::StateBackend;
pub use stuck::{
    NativeStuck, STUCK_EXIT_STATUS, StuckAction, StuckPolicy, request_exit, stuck_exit_requested,
};
#[cfg(all(feature = "reader", feature = "writer"))]
pub use topic_route::mount_topics;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use topics::PluginTopics;
#[cfg(feature = "extensions")]
pub use wasm::WasmPlugin;
#[cfg(feature = "extensions")]
pub use wasm_load::load_modules;
