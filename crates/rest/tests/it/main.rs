//! oss-rest's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 15 linked 15 times.

mod authorizer;
mod bodies;
mod content_encoding;
mod divert;
mod fallback;
mod guard;
mod local;
mod observer;
mod preface;
mod request_hook;
mod robustness;
mod search_queue;
mod server;
#[path = "../support/mod.rs"]
mod support;
mod tenant_metadata;
mod trace_context;
