//! oss-janitor's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 9 linked 9 times.

mod extension_blobs;
mod gc;
mod gc_compact;
mod gc_scope;
mod node_log;
mod orphans;
mod point_in_time_pins;
mod published;
mod virtual_lifecycle;
