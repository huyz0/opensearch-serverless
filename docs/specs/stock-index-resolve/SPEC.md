# Stock index-name resolution

## Serves

[ADR 0227](../../adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md), phase 3: the cluster-manager actions a Rust leader serves (get settings, which `_cat/indices` needs, then delete, create, settings, aliases, rollover) name indices by expression. Java resolves those against the applied state with `IndexNameExpressionResolver`, and the leader must resolve them the same way, or it acts on other indices than a Java manager would.

## Change

`oss_stock_cluster_state::resolve::concrete_index_names(state, options, expressions)`, a port of `IndexNameExpressionResolver.concreteIndexNames` at 3.10.0, with `Glob.globMatch` as `simple_match`:

- no expression, `_all` and `*` expand to the state's indices the options' open, closed and hidden states allow, plus each data stream's backing indices when data streams are included;
- `*` patterns match indices, aliases and data streams by name; an alias or data stream stands for its indices; a hidden index or alias is matched only when hidden ones are expanded, or by a pattern that starts with a dot as the name does;
- a `-` expression after a pattern takes its matches out; before any pattern it is a name;
- missing names, aliases where aliases are ignored, aliases to several indices where that is forbidden, closed indices where they are forbidden, frozen indices where throttled ones are ignored, and names starting with `_` follow the Java's options and fail with its first resolution error, its class and message given by `ResolveError::java`;
- date math (`<` ... `>`) is refused by name (`ResolveError::Unsupported`), not resolved;
- of several resolution errors the first is reported, and a closed index refused with `IllegalArgumentException` wins at once, as the Java throws it.

Known limits:

- Once a pattern or a missing name is in the list, the Java walks the expanded names in `HashSet` order, and when several of them fail differently, which error it reports follows that order. This port walks them sorted, so in that case it can report another of the same errors. Names that all exist keep the request's order, as in the Java.
- The names come back sorted, not in hash-set order; no answer depends on their order.
- `concreteIndexNames` only: no write-index resolution (`resolveToWriteIndex`), no preserved aliases or data streams, no list of accepted expressions, no system-index deprecation warning. Rollover, aliases and index-by-alias callers need those added before they use it.
- The name lookup is built on each call, where the Java caches it per metadata; a caller on a large state should build it once per applied state.

## Acceptance criteria

- AC-1: for every pairing of 32 expression lists (names, patterns, exclusions of names, aliases and `_all`, aliases, a hidden alias, a data stream, missing, closed, frozen, invalid and empty names, a `<` without a `>`, and pairs whose errors compete) with 17 `IndicesOptions` (the Java's named ones and edge sets), with and without data streams, and of 5 of them over a state with no index, the resolution is the names or the exception class and message that 3.10.0's own resolver gives over the same state.
- AC-2: `simple_match` is `Glob.globMatch`; date math is refused by name.
- AC-3: the crate stays at its layer (`scripts/check-layering.py`) and every module under 500 lines.

## Test plan

- AC-1: `crates/stock-cluster-state/tests/resolve.rs` over `crates/stock-cluster-state/tests/fixtures/resolve/resolve.txt`, written by `ResolveRecordings.java`.
- AC-2: `crates/stock-cluster-state/src/resolve/tests.rs`.
- AC-3: `scripts/tree-checks.sh`.

## S3 request budget

None: resolution reads the applied state only.

## Switch

None: nothing calls it yet; the leader's actions that resolve indices use it as they land.
