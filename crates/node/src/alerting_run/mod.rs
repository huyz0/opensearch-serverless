//! The alerting runner: which monitors this node runs, found without polling
//! any monitor, and their runs (ADR 0075).

mod kinds;
mod placement;
mod rev_cache;
mod schedule;

pub use schedule::{Candidate, Scheduler, TickReport};
