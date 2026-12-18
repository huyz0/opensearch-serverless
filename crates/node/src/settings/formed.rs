//! The cluster's record of where its catalog lives: a reserved key in the
//! cluster settings register (`boot::formation` writes and checks it). It
//! is not a setting: no update may name it, a snapshot restore never
//! writes it, and the settings API never shows it.

/// The reserved key: `blob` or `group`.
pub(crate) const FORMED: &str = "serverless.state.metadata.formed";

/// Whether `key` is the reserved record.
pub(crate) fn reserved(key: &str) -> bool {
    key == FORMED
}
