//! Whether a node compiles Painless source itself
//! (`serverless.scripting.painless.native_compile`, on by default in a node,
//! which sets it at start; see docs/adr/0069).

use std::sync::atomic::{AtomicBool, Ordering};

static NATIVE_COMPILE: AtomicBool = AtomicBool::new(false);

/// Sets whether Painless source is compiled natively. Process-wide: set once
/// at start, before a search runs.
pub fn set_native_compile(on: bool) {
    NATIVE_COMPILE.store(on, Ordering::Relaxed);
}

/// Bounds what a Painless script may allocate, how large it may be, how many
/// statements one invocation runs and how many a search's script runs on a
/// segment (ADR 0069, docs/specs/painless-limits) when `on`, and lifts the
/// bounds when not. Process-wide, as the switch is.
pub fn set_limits(on: bool) {
    use lucene_painless::arena;
    if on {
        arena::set_limits(arena::DEFAULT_INVOCATION, arena::DEFAULT_VALUE);
        arena::set_ir_nodes(arena::DEFAULT_IR_NODES);
        arena::set_steps_limit(arena::DEFAULT_STEPS);
        arena::set_search_steps_limit(arena::DEFAULT_SEARCH_STEPS);
    } else {
        arena::set_limits(usize::MAX, usize::MAX);
        arena::set_ir_nodes(usize::MAX);
        arena::set_steps_limit(u64::MAX);
        arena::set_search_steps_limit(u64::MAX);
    }
}

/// Whether Painless source is compiled natively.
pub fn native_compile() -> bool {
    #[cfg(test)]
    if let Some(on) = THIS_THREAD.with(std::cell::Cell::get) {
        return on;
    }
    NATIVE_COMPILE.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    static THIS_THREAD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Sets the switch for the calling test's thread alone, so a test needs no
/// lock against the others that run in parallel.
#[cfg(test)]
pub(crate) fn set_for_this_thread(on: bool) {
    THIS_THREAD.with(|c| c.set(Some(on)));
}

#[cfg(test)]
mod tests {
    use lucene_painless::arena;

    // The limits are process-wide; the statement limits are the ones no other
    // test of this crate reads, so setting and lifting them here races nothing.
    #[test]
    fn the_switch_sets_the_statement_limits_and_lifts_them() {
        super::set_limits(true);
        let on = (arena::steps_limit(), arena::search_steps_limit());
        super::set_limits(false);
        let off = (arena::steps_limit(), arena::search_steps_limit());
        assert_eq!(on, (arena::DEFAULT_STEPS, arena::DEFAULT_SEARCH_STEPS));
        assert_eq!(off, (u64::MAX, u64::MAX));
    }
}
