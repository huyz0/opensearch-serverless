//! oss-ext-wasm's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 8 linked 8 times.

mod analyzer;
#[path = "../common/mod.rs"]
mod common;
mod cost;
mod host_call;
mod hostile;
mod meter;
mod recorded;
mod reserve;
mod soak;
