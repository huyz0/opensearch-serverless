//! The keys only a native library states in its `plugin` object
//! ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! section 1a): how its calls may overlap, how a panic ends, and whose
//! allocator it uses.

use crate::descriptor::{DescriptorError, Members};
use crate::json::Value;

/// Whether the library may be called from several threads at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Threading {
    /// The host serialises calls to the library.
    Serial,
    /// The library is thread-safe; calls overlap up to the bulkhead.
    Concurrent,
}

/// What a panic in the library does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanicMode {
    /// A panic unwinds to the SDK's wrapper, which answers a failure.
    Unwind,
    /// A panic aborts the process; a library that says so is refused.
    Abort,
}

/// Whose allocator the library's heap comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allocator {
    /// The library's own: outside the host's reservations.
    System,
    /// The host's, through the table's `alloc` and `free`.
    Host,
}

/// The three keys as stated; unstated ones keep their defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeKeys {
    pub(crate) threading: Option<Threading>,
    pub(crate) panic: PanicMode,
    pub(crate) allocator: Allocator,
}

fn word<'a>(head: &'a Members, key: &str) -> Result<Option<&'a str>, DescriptorError> {
    match head.get(key) {
        None => Ok(None),
        Some(Value::Str(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(DescriptorError::at(
            &format!("plugin.{key}"),
            "not a string",
        )),
    }
}

/// Reads the three keys from the `plugin` object.
pub(crate) fn read(head: &Members) -> Result<NativeKeys, DescriptorError> {
    let threading = match word(head, "threading")? {
        None => None,
        Some("serial") => Some(Threading::Serial),
        Some("concurrent") => Some(Threading::Concurrent),
        Some(_) => {
            return Err(DescriptorError::at(
                "plugin.threading",
                "not `serial` or `concurrent`",
            ));
        }
    };
    let panic = match word(head, "panic")? {
        None | Some("unwind") => PanicMode::Unwind,
        Some("abort") => PanicMode::Abort,
        Some(_) => {
            return Err(DescriptorError::at(
                "plugin.panic",
                "not `unwind` or `abort`",
            ));
        }
    };
    let allocator = match word(head, "allocator")? {
        None | Some("system") => Allocator::System,
        Some("host") => Allocator::Host,
        Some(_) => {
            return Err(DescriptorError::at(
                "plugin.allocator",
                "not `system` or `host`",
            ));
        }
    };
    Ok(NativeKeys {
        threading,
        panic,
        allocator,
    })
}

/// What loading a dynamic library requires of those keys.
pub(crate) fn judge(keys: &NativeKeys) -> Result<(), DescriptorError> {
    if keys.threading.is_none() {
        return Err(DescriptorError::at("plugin.threading", "missing"));
    }
    if keys.panic == PanicMode::Abort {
        return Err(DescriptorError::at(
            "plugin.panic",
            "a plugin that aborts on panic is not accepted",
        ));
    }
    Ok(())
}
