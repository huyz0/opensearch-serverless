//! oss-cluster's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 14 linked 14 times.

mod copies;
mod disk_tiers;
mod holdings;
mod leases;
mod log_ensemble;
mod log_ensemble_bound;
mod log_ensemble_forget;
mod peer_candidates;
mod pins;
mod pins_claim;
mod placement;
mod ramp_config;
mod routing;
mod zones;
