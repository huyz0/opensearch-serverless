//! Test-only helpers shared across the workspace.
//!
//! Holds the counting allocator used to assert peak memory under load,
//! [`TempDir`], a directory a test owns, and [`budget`], the object-store
//! request budgets a gate checks a measurement against, [`ports`], ports a
//! test names before anything binds them, and [`stock_fixtures`],
//! the transport frames recorded from a stock cluster by `scripts/stock-rig`. Used only as a dev-dependency.
//!
//! The allocator is the pinned `cap` crate's `Cap<System>` with its `stats`
//! feature, so this repository holds no `unsafe` of its own. Install it in a
//! test binary of its own (an integration test file with one test), because
//! the counters are process-wide and any other test running at the same time
//! would add to them:
//!
//! ```
//! use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
//!
//! #[global_allocator]
//! static ALLOC: CountingAllocator = counting_allocator();
//!
//! let window = PeakWindow::start(&ALLOC);
//! let v = vec![0u8; 4096];
//! assert!(window.peak_bytes() >= 4096);
//! drop(v);
//! ```

pub mod budget;
#[cfg(feature = "index")]
pub mod index;
mod peak;
pub mod ports;
pub mod stock_fixtures;
mod temp;

pub use peak::{
    CountingAllocator, PeakExceeded, PeakWindow, assert_peak_below, counting_allocator,
};
pub use temp::TempDir;
