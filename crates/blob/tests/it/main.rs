//! oss-blob's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 23 linked 23 times.

#[cfg(feature = "emulator")]
mod emulator;
mod export_store;
mod fs;
mod guard;
#[path = "../hedge_bench/mod.rs"]
mod hedge_bench;
mod hedge_get;
mod hedge_get_bench;
#[cfg(feature = "emulator")]
mod hedge_get_rustfs;
mod read_only;
#[cfg(feature = "emulator")]
mod registers;
#[cfg(feature = "emulator")]
mod rounds;
mod rustfs;
#[cfg(feature = "emulator")]
mod s3;
#[cfg(feature = "emulator")]
mod shard_copy;
mod shard_copy_checksums;
#[cfg(feature = "emulator")]
mod shard_copy_extents;
#[cfg(feature = "emulator")]
mod shard_copy_faults;
#[cfg(feature = "emulator")]
mod shared;
mod source_roots;
#[cfg(all(feature = "emulator", feature = "conformance"))]
mod state_conformance;
#[cfg(feature = "conformance")]
mod state_conformance_faults;
#[cfg(feature = "emulator")]
mod state_list_values;
#[cfg(feature = "emulator")]
mod state_shaped;
#[cfg(feature = "emulator")]
mod state_watch;
