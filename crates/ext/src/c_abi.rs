//! The C ABI of a native plugin library ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! section 1a): `#[repr(C)]` data and the names of the symbols a library
//! exports. Nothing here calls across the boundary, so nothing here is
//! `unsafe`; the loader that does is its own crate.
//!
//! Two rules shape every type. Memory crosses the boundary only for the
//! length of one call, and **whoever fills a buffer was given it**: the host
//! never returns memory it allocated and a plugin never hands the host memory
//! it allocated. A function that cannot fit its answer reports the length it
//! needed and writes nothing.

use std::ffi::c_void;

/// The symbol that answers the packed plugin API the library was built for.
pub const SYMBOL_ABI: &str = "oss_plugin_abi";
/// The symbol that writes the manifest JSON into a buffer the host owns.
pub const SYMBOL_MANIFEST: &str = "oss_plugin_manifest";
/// The symbol that starts the plugin with the host table.
pub const SYMBOL_INIT: &str = "oss_plugin_init";
/// The symbol that runs one point.
pub const SYMBOL_CALL: &str = "oss_plugin_call";
/// The symbol that stops the plugin, called only at process exit.
pub const SYMBOL_SHUTDOWN: &str = "oss_plugin_shutdown";

/// Bytes the host lends a plugin, valid for the length of one call.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OssSlice {
    /// First byte; may be dangling when `len` is zero.
    pub ptr: *const u8,
    /// How many bytes follow.
    pub len: usize,
}

/// A buffer the caller owns and the callee fills: `cap` is the most it may
/// write and `len` is how much it did, or, when the answer did not fit, how
/// much it needed.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OssBuf {
    /// First byte of the region.
    pub ptr: *mut u8,
    /// Size of the region, reserved by the caller before the call.
    pub cap: usize,
    /// Set by the callee.
    pub len: usize,
}

/// `call(ctx, op, input, out)`: runs a host operation. Zero or more is the
/// number of bytes written to `out`; a negative word is a
/// [`HostError::code`](crate::host::HostError::code), and `-4` leaves the
/// length the answer needed in `out.len`.
pub type HostCallFn = extern "C" fn(*mut c_void, OssSlice, OssSlice, *mut OssBuf) -> i32;
/// `alloc(ctx, size, align)`: memory charged to the `Extensions` pool, null
/// when refused.
pub type HostAllocFn = extern "C" fn(*mut c_void, usize, usize) -> *mut u8;
/// `free(ctx, ptr, size, align)`: returns memory `alloc` gave.
pub type HostFreeFn = extern "C" fn(*mut c_void, *mut u8, usize, usize);

/// The table the host gives a plugin. It starts with its own size and
/// version and only ever grows at the end, so a plugin built for an older
/// host reads the fields it knows and one built for a newer host sees a
/// `size` too small and refuses to start.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OssHost {
    /// `size_of` the table the host built.
    pub size: usize,
    /// The packed plugin API of the host.
    pub version: u32,
    /// Handed back to every function below.
    pub ctx: *mut c_void,
    /// Runs a host operation; a capability not granted answers denied.
    pub call: HostCallFn,
    /// The host's allocator.
    pub alloc: HostAllocFn,
    /// The host's deallocator.
    pub free: HostFreeFn,
}

/// The size of the table at API 1.0, the least a 1.0 plugin accepts.
pub const HOST_TABLE_SIZE_1_0: usize = std::mem::size_of::<OssHost>();

/// Why a plugin or host refuses the other's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableError {
    /// The table is smaller than the fields the reader needs.
    TooSmall {
        /// What the table said.
        size: usize,
        /// What the reader needs.
        needed: usize,
    },
    /// The packed API is refused by the version rule.
    Version(crate::VersionError),
}

/// Judges a table's `size` and `version` before any field past them is read.
///
/// # Errors
///
/// [`TableError`]: too small for `needed` bytes, or an API the version rule
/// refuses.
pub fn table_accepted(size: usize, version: u32, needed: usize) -> Result<(), TableError> {
    if size < needed {
        return Err(TableError::TooSmall { size, needed });
    }
    crate::abi_accepted(version).map_err(TableError::Version)
}
