//! The writer-role and node-boot tests, built as one test binary: each file is a module, and every test still runs
//! as its own process under nextest. One binary links once, where twenty linked twenty times.

mod boot_tombstone;
mod branch_store;
mod bucket_orphans;
mod bucket_wiring;
mod bulk_handler;
mod cluster_live;
mod cluster_owner;
mod cluster_prepare;
mod descriptor_routes;
mod exit_gate;
mod forward;
mod forward_give_up;
mod index_cache;
mod index_info;
mod manifest_docs;
mod orphan_timer;
mod owner_cache;
mod publish_age;
mod publish_read;
mod reclaim_gate;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#[path = "../support/mod.rs"]
mod support;
mod tombstone_pass;
mod write_gate;
mod writer_calls;
mod writer_ebs;
mod writer_ebs_bound;
mod writer_ebs_own;
mod writer_ebs_prepare;
mod writer_ebs_reap;
mod writer_ebs_reopen;
mod writer_ebs_roll;
mod writer_ebs_takeover;
mod writer_first;
mod writer_growth_gate;
mod writer_heads;
mod writer_janitor;
mod writer_logged;
mod writer_mixed_bulk;
mod writer_newest;
mod writer_open_crash;
mod writer_open_logged;
mod writer_opener;
mod writer_opener_pins;
mod writer_opener_rig;
mod writer_packs;
mod writer_pinned_takeover;
mod writer_pressure;
mod writer_publish;
mod writer_publish_timer;
mod writer_role;
mod writer_staging;
mod writer_takeover;
mod writer_takeover_memory;
