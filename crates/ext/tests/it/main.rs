//! oss-ext's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 26 linked 26 times.

mod abi;
mod analyzer;
mod breaker;
mod c_abi;
mod caller;
mod descriptor;
mod doc_sink;
mod egress;
mod host;
mod job;
mod lifecycle;
mod manifest;
mod manifest_ceilings;
mod manifest_native;
mod manifest_routes;
mod manifest_schedules;
mod manifest_settings;
mod manifest_wasm;
mod membership;
mod meta_topics;
mod native;
mod pin;
mod rest;
mod schedule;
mod search;
mod state;
