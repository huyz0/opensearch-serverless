//! Whether the node compiles Painless source itself, and the bounds a script
//! runs under, which the cluster register may lower while the node runs.

use oss_mem::MemoryBudget;
use oss_reader::painless_switch::{self, Limits};
use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, Source};

/// `serverless.scripting.painless.native_compile`
/// (`OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE`): whether a Painless script is
/// compiled by this node's Rust front end and run by its engine, under the
/// per-script bounds. Default `true` (docs/specs/painless-default-on); `false`
/// refuses a Painless script, as an expression-only node does (docs/adr/0069).
/// Node scope only: the switch is process-wide.
pub const NATIVE_COMPILE: BoolSetting = BoolSetting::new(
    "serverless.scripting.painless.native_compile",
    true,
    Scope::Node,
    "Compile Painless scripts in this node instead of refusing them.",
);

// CAST: the engine's defaults are far below i64::MAX.
#[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
const fn long(n: u64) -> i64 {
    n as i64
}

/// `serverless.scripting.painless.max_invocation_bytes`: the bytes one
/// invocation of a script may allocate in all. At most the engine's default,
/// 4 MiB.
pub const MAX_INVOCATION_BYTES: LongSetting = LongSetting::new(
    "serverless.scripting.painless.max_invocation_bytes",
    long(Limits::DEFAULT.invocation_bytes as u64),
    1,
    long(Limits::DEFAULT.invocation_bytes as u64),
    Scope::Node,
    "The bytes one invocation of a Painless script may allocate in all; a script that \
     allocates more fails. At most the default, 4 MiB.",
)
.dynamic();

/// `serverless.scripting.painless.max_value_bytes`: the bytes one string or
/// collection a script makes may hold. At most the default, 1 MiB.
pub const MAX_VALUE_BYTES: LongSetting = LongSetting::new(
    "serverless.scripting.painless.max_value_bytes",
    long(Limits::DEFAULT.value_bytes as u64),
    1,
    long(Limits::DEFAULT.value_bytes as u64),
    Scope::Node,
    "The bytes one string or collection a Painless script makes may hold. At most the \
     default, 1 MiB.",
)
.dynamic();

/// `serverless.scripting.painless.max_ir_nodes`: how large a script may be,
/// checked when it is compiled. At most the default, 20,000.
pub const MAX_IR_NODES: LongSetting = LongSetting::new(
    "serverless.scripting.painless.max_ir_nodes",
    long(Limits::DEFAULT.ir_nodes as u64),
    1,
    long(Limits::DEFAULT.ir_nodes as u64),
    Scope::Node,
    "How many IR nodes a Painless script may compile to. Checked at compile: a script the \
     node compiled before a lower value keeps running until it leaves the compile cache. At \
     most the default, 20,000.",
)
.dynamic();

/// `serverless.scripting.painless.max_statements`: the statements one
/// invocation may run. At most the default, 10,000,000.
pub const MAX_STATEMENTS: LongSetting = LongSetting::new(
    "serverless.scripting.painless.max_statements",
    long(Limits::DEFAULT.statements),
    1,
    long(Limits::DEFAULT.statements),
    Scope::Node,
    "The statements one invocation of a Painless script may run. At most the default, \
     10,000,000.",
)
.dynamic();

/// `serverless.scripting.painless.max_search_statements`: the statements a
/// search's script may run on one segment, over all its invocations. At most
/// the default, 1,000,000,000.
pub const MAX_SEARCH_STATEMENTS: LongSetting = LongSetting::new(
    "serverless.scripting.painless.max_search_statements",
    long(Limits::DEFAULT.search_statements),
    1,
    long(Limits::DEFAULT.search_statements),
    Scope::Node,
    "The statements a search's Painless script may run on one segment, over all its \
     invocations. At most the default, 1,000,000,000.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    NATIVE_COMPILE.setting(),
    MAX_INVOCATION_BYTES.setting(),
    MAX_VALUE_BYTES.setting(),
    MAX_IR_NODES.setting(),
    MAX_STATEMENTS.setting(),
    MAX_SEARCH_STATEMENTS.setting(),
];

/// The limits `source` names over `now`: each limit set there and in bounds,
/// the default for each not set, and `now`'s for each out of bounds, with a
/// message for each of those.
// A node without the writer runs no cluster settings thread to call it.
#[cfg_attr(not(feature = "writer"), allow(dead_code))]
pub(crate) fn limits_from(source: &dyn Source, now: Limits) -> (Limits, Vec<String>) {
    // ALLOC: one message a refused value, at most five.
    let mut refused = Vec::new();
    let mut read = |setting: &LongSetting, kept: u64| match setting.get(source) {
        Ok(v) => u64::try_from(v).unwrap_or(kept),
        Err(e) => {
            refused.push(e.message);
            kept
        }
    };
    let size = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let limits = Limits {
        invocation_bytes: size(read(&MAX_INVOCATION_BYTES, wide(now.invocation_bytes))),
        value_bytes: size(read(&MAX_VALUE_BYTES, wide(now.value_bytes))),
        ir_nodes: size(read(&MAX_IR_NODES, wide(now.ir_nodes))),
        statements: read(&MAX_STATEMENTS, now.statements),
        search_statements: read(&MAX_SEARCH_STATEMENTS, now.search_statements),
    };
    (limits, refused)
}

/// Puts the Painless limits `source` names in force when the node compiles
/// Painless; a node that does not runs no script, and its limits stay lifted.
/// A value out of bounds keeps the limit in force and is reported on stderr.
// A node without the writer runs no cluster settings thread to call it.
#[cfg_attr(not(feature = "writer"), allow(dead_code))]
pub(crate) fn apply_limits(source: &dyn Source) {
    if !painless_switch::native_compile() {
        return;
    }
    let now = Limits::current();
    let (limits, refused) = limits_from(source, now);
    for why in refused {
        oss_obs::warn!(
            "cluster setting refused, the Painless limit in force is kept",
            why = &why
        );
    }
    if limits != now {
        painless_switch::set_limits_to(limits);
    }
}

/// With the Painless switch on, reserves the compile cache's bytes from the
/// query-execution pool and turns the cache on; a pool that cannot hold them
/// leaves it off (docs/specs/painless-compile-cache). Returns the budget.
pub(crate) fn installing_compile_cache(budget: &MemoryBudget) -> MemoryBudget {
    oss_reader::painless_cache::remove();
    painless_switch::set_limits(painless_switch::native_compile());
    if !oss_reader::painless_switch::native_compile() {
        return budget.clone();
    }
    if let Ok(reservation) = budget.try_reserve(
        oss_mem::Pool::QueryExecution,
        oss_reader::painless_cache::CACHE_BYTES,
    ) {
        oss_reader::painless_cache::install(Box::new(reservation));
    }
    budget.clone()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn source(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_register_with_no_limit_names_the_defaults() {
        let lowered = Limits {
            statements: 5,
            ir_nodes: 3,
            ..Limits::DEFAULT
        };
        let (limits, refused) = limits_from(&source(&[]), lowered);
        assert_eq!(limits, Limits::DEFAULT);
        assert!(refused.is_empty());
    }

    #[test]
    fn each_limit_set_is_the_one_in_force() {
        let (limits, refused) = limits_from(
            &source(&[
                ("serverless.scripting.painless.max_invocation_bytes", "4096"),
                ("serverless.scripting.painless.max_value_bytes", "1024"),
                ("serverless.scripting.painless.max_ir_nodes", "500"),
                ("serverless.scripting.painless.max_statements", "1000"),
                (
                    "serverless.scripting.painless.max_search_statements",
                    "2000",
                ),
            ]),
            Limits::DEFAULT,
        );
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(
            limits,
            Limits {
                invocation_bytes: 4096,
                value_bytes: 1024,
                ir_nodes: 500,
                statements: 1000,
                search_statements: 2000,
            }
        );
    }

    #[test]
    fn a_value_out_of_bounds_keeps_the_limit_in_force() {
        let now = Limits {
            statements: 77,
            ..Limits::DEFAULT
        };
        for bad in ["0", "-1", "10000001", "many"] {
            let (limits, refused) = limits_from(
                &source(&[("serverless.scripting.painless.max_statements", bad)]),
                now,
            );
            assert_eq!(limits.statements, 77, "{bad}");
            assert_eq!(refused.len(), 1, "{bad}");
        }
    }

    #[test]
    fn the_bounds_reach_at_most_the_engine_defaults() {
        for (setting, most) in [
            (
                &MAX_INVOCATION_BYTES,
                Limits::DEFAULT.invocation_bytes as u64,
            ),
            (&MAX_VALUE_BYTES, Limits::DEFAULT.value_bytes as u64),
            (&MAX_IR_NODES, Limits::DEFAULT.ir_nodes as u64),
            (&MAX_STATEMENTS, Limits::DEFAULT.statements),
            (&MAX_SEARCH_STATEMENTS, Limits::DEFAULT.search_statements),
        ] {
            assert_eq!(setting.default(), most as i64);
            assert!(setting.parse(&most.to_string()).is_ok());
            assert!(setting.parse(&(most + 1).to_string()).is_err());
            assert!(setting.parse("0").is_err());
            assert!(setting.parse("1").is_ok());
        }
    }
}
