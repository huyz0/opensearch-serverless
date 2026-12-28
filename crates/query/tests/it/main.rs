//! oss-query's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 32 linked 32 times.

mod aggregates;
mod common;
// ARITH: the evaluator runs over six small recorded documents; an overflow panics
// the test, which fails it as it should. The fixtures are read once.
#[path = "../support/eval.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]
mod eval;
mod expr_round;
mod expressions;
mod lexer_edges;
mod lowering;
mod meta;
mod parser_bounds;
mod ppl_bin;
mod ppl_dedup;
mod ppl_describe;
mod ppl_equals_sql;
mod ppl_eval;
mod ppl_fillnull;
mod ppl_flatten;
mod ppl_grok;
mod ppl_having_or;
mod ppl_join;
mod ppl_parse;
mod ppl_percentile;
mod ppl_reverse;
mod ppl_span;
mod ppl_window;
mod recorded;
mod recorded_ppl;
mod results;
mod sql_filter;
mod sql_join;
mod sql_multi;
mod sql_params;
mod sql_window;
mod where_script;
