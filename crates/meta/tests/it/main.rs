//! oss-meta's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 13 linked 13 times.

mod ad_checkpoint;
mod change_hook;
mod change_hook_scoped;
mod descriptors;
mod stock_delta;
mod stock_delta_refusals;
#[path = "../stock_delta_support/mod.rs"]
mod stock_delta_support;
mod stock_export;
mod stock_export_concurrent;
mod stock_export_faults;
#[path = "../stock_export_support/mod.rs"]
mod stock_export_support;
mod stock_export_take;
mod stock_plan;
mod stock_read;
mod stock_restore;
