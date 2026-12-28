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

/// What a Painless script may use: bytes an invocation and a value, IR nodes
/// a compile, statements an invocation and statements a search's script runs
/// on a segment (ADR 0069, docs/specs/painless-limits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Bytes one invocation may allocate in all.
    pub invocation_bytes: usize,
    /// Bytes one string or collection may hold.
    pub value_bytes: usize,
    /// IR nodes a script may lower to, checked when it is compiled.
    pub ir_nodes: usize,
    /// Statements one invocation may run.
    pub statements: u64,
    /// Statements a search's script may run on one segment.
    pub search_statements: u64,
}

impl Limits {
    /// The engine's defaults.
    pub const DEFAULT: Self = Self {
        invocation_bytes: lucene_painless::arena::DEFAULT_INVOCATION,
        value_bytes: lucene_painless::arena::DEFAULT_VALUE,
        ir_nodes: lucene_painless::arena::DEFAULT_IR_NODES,
        statements: lucene_painless::arena::DEFAULT_STEPS,
        search_statements: lucene_painless::arena::DEFAULT_SEARCH_STEPS,
    };

    /// No bound at all.
    pub const LIFTED: Self = Self {
        invocation_bytes: usize::MAX,
        value_bytes: usize::MAX,
        ir_nodes: usize::MAX,
        statements: u64::MAX,
        search_statements: u64::MAX,
    };

    /// The limits in force now.
    #[must_use]
    pub fn current() -> Self {
        use lucene_painless::arena;
        let (invocation_bytes, value_bytes) = arena::limits();
        Self {
            invocation_bytes,
            value_bytes,
            ir_nodes: arena::ir_nodes(),
            statements: arena::steps_limit(),
            search_statements: arena::search_steps_limit(),
        }
    }
}

/// Puts `limits` in force for every later compile and invocation.
/// Process-wide: each limit is stored on its own, so an invocation running
/// while they change may see some of the new ones and some of the old.
pub fn set_limits_to(limits: Limits) {
    use lucene_painless::arena;
    arena::set_limits(limits.invocation_bytes, limits.value_bytes);
    arena::set_ir_nodes(limits.ir_nodes);
    arena::set_steps_limit(limits.statements);
    arena::set_search_steps_limit(limits.search_statements);
}

/// Bounds what a Painless script may use at the engine's defaults when `on`,
/// and lifts the bounds when not. Process-wide, as the switch is.
pub fn set_limits(on: bool) {
    set_limits_to(if on { Limits::DEFAULT } else { Limits::LIFTED });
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

    // One test: the limits are process-wide, and the statement limits are
    // the ones no other test of this crate reads, so setting them here races
    // nothing.
    #[test]
    fn the_switch_sets_the_statement_limits_and_lifts_them() {
        super::set_limits(true);
        let on = (arena::steps_limit(), arena::search_steps_limit());
        super::set_limits(false);
        let off = (arena::steps_limit(), arena::search_steps_limit());
        // Just under the defaults: no script of another test comes near them.
        let lower = super::Limits {
            statements: arena::DEFAULT_STEPS - 1,
            search_statements: arena::DEFAULT_SEARCH_STEPS - 1,
            ..super::Limits::current()
        };
        super::set_limits_to(lower);
        let read = super::Limits::current();
        super::set_limits(true);
        assert_eq!(on, (arena::DEFAULT_STEPS, arena::DEFAULT_SEARCH_STEPS));
        assert_eq!(off, (u64::MAX, u64::MAX));
        assert_eq!(
            (read.statements, read.search_statements),
            (arena::DEFAULT_STEPS - 1, arena::DEFAULT_SEARCH_STEPS - 1)
        );
    }
}
