//! What a Rust plugin library links to speak the C ABI of `oss_ext::c_abi`
//! ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! section 1a): implement [`Plugin`] and write `export_plugin!(MyPlugin);`.
//!
//! Every export is wrapped in `catch_unwind`, so a panic in the plugin
//! answers the module-failure status and never unwinds into the host.

mod allocator;
mod export;
mod host;
mod points;
mod rest;
mod state;

pub use allocator::HostAllocator;
pub use export::{Failure, Plugin};
pub use host::Host;
pub use oss_ext::Status;
pub use oss_ext::host::HostError;
pub use oss_ext::rest::{Method, RestRequest, RestResponse};
pub use oss_ext::state::Put as StatePut;
pub use points::PointNames;
pub use rest::serve_rest;

/// What the generated exports call. Not for plugin code.
#[doc(hidden)]
pub mod private {
    pub use crate::allocator::install as install_allocator;
    pub use crate::export::{abi, call, init, manifest, shutdown};
    pub use oss_ext::c_abi::{OssBuf, OssHost, OssSlice};
}

/// Exports the five symbols a native plugin library needs, for the type that
/// implements [`Plugin`].
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        /// The API this library was built for.
        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        pub extern "C" fn oss_plugin_abi() -> u32 {
            $crate::private::abi()
        }

        /// Writes the manifest into the host's buffer.
        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn oss_plugin_manifest(out: *mut $crate::private::OssBuf) -> i32 {
            $crate::private::manifest::<$plugin>(out)
        }

        /// Starts the plugin with the host's table.
        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn oss_plugin_init(
            host: *const $crate::private::OssHost,
            instance: *mut *mut ::std::ffi::c_void,
        ) -> i32 {
            $crate::private::init::<$plugin>(host, instance)
        }

        /// Runs one point.
        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn oss_plugin_call(
            instance: *mut ::std::ffi::c_void,
            point: u32,
            input: $crate::private::OssSlice,
            out: *mut $crate::private::OssBuf,
        ) -> i32 {
            $crate::private::call::<$plugin>(instance, point, input, out)
        }

        /// Stops the plugin, called only at process exit.
        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn oss_plugin_shutdown(instance: *mut ::std::ffi::c_void) {
            $crate::private::shutdown::<$plugin>(instance)
        }
    };
}
