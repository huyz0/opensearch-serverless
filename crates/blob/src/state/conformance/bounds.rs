//! The checks on what a register holds: a buffer shorter than the value,
//! and the largest value a store accepts.

use super::{Checked, Violation, applied, fail, key, ok};
use crate::register::SwapOutcome;
use crate::state::StateStore;

// A short buffer is refused as one, so a caller can read again larger.
pub(super) fn short_read(store: &dyn StateStore, k: &str) -> Checked<()> {
    let g = applied("short_read_create", store.create(k, &[b'v'; 64]))?;
    let read = store.read(k, &mut [0u8; 8]);
    let _ = store.delete(k, g);
    match read {
        Err(e) if e.is_short_buffer() => Ok(()),
        other => fail(
            "short_read_refused_as_short",
            other.map(|r| r.map(|r| r.len)),
        ),
    }
}

/// Checks that a value of exactly `store.max_value()` bytes is stored and
/// one byte more is refused without changing the register.
///
/// # Errors
///
/// The first [`Violation`] found.
pub fn check_size_bound(store: &dyn StateStore, prefix: &str) -> Result<(), Violation> {
    let k = key(prefix, "big");
    let over = key(prefix, "big-over");
    let max = store.max_value();
    // ALLOC: max_value() bytes, plus one more and a read buffer of the same
    // size; test support only.
    let mut value = vec![b'v'; max];
    let mut buf = vec![0u8; max.saturating_add(1)];
    let g = applied("max_value_accepted", store.create(&k, &value))?;
    match store.read(&k, &mut buf) {
        Ok(Some(r)) if r.generation == g && buf.get(..r.len) == Some(&value[..]) => {}
        other => return fail("max_value_reads_back", other.map(|r| r.map(|r| r.len))),
    }
    value.push(b'v');
    if let Ok(SwapOutcome::Applied(g2)) = store.swap(&k, g, &value) {
        let _ = store.delete(&k, g2);
        return fail("over_max_value_refused", max);
    }
    if let Ok(SwapOutcome::Applied(g2)) = store.create(&over, &value) {
        let _ = store.delete(&over, g2);
        return fail("over_max_value_create_refused", max);
    }
    let held = match store.read(&k, &mut buf) {
        Ok(Some(r)) => Some((r.generation, r.len)),
        Ok(None) => None,
        Err(e) => return fail("over_max_value_refused", e),
    };
    if held != Some((g, max)) || !ok("over_max_value_refused", store.delete(&k, g))? {
        return fail("over_max_value_refused", (held, g));
    }
    Ok(())
}
