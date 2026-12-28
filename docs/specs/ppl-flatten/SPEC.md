# PPL, slice 7: flatten

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md), order of work item 5. The references are the recorded `ppl-flatten`, `ppl-flatten-all`, `ppl-flatten-as` and `ppl-flatten-after-fields` (stock 3.10.0).

## Change

`flatten <object> [as (<name>, ...)]` lifts the leaves directly under an object field into columns of their own, named by the leaf (`address.street` becomes `street`) or by the given names, in leaf-name order. The object's own column stays. With no `fields` before it, the lifted columns follow the existing ones, and a later `fields` may name them; after an explicit `fields` the plugin adds nothing, so neither does this. A later `fields - ...` keeps them. The object must be an object of the mapping whose children are all leaves; an object inside it, a name count that differs from the leaf count, and a flattened name used by `where`, `sort` or `stats` are 400s. Naming an object in `fields` now returns the object as a `struct` column in PPL. No request and no `script` key: the body asks `_source` for the leaves and the object.

## Acceptance criteria

- AC-1: the four recorded statements give stock's rows and schema (`crates/query/tests/it/recorded_ppl.rs`, `ppl-flatten` off its `LATER` list).
- AC-2: the lifted names resolve in a later `fields` and in `fields -`; a name that is also a mapped field keeps meaning the field (`crates/query/tests/it/ppl_flatten.rs`).
- AC-3: a non-object, a nested object, a wrong count of names, and a flattened name in `where` are a 400 and no search runs.

## S3 request budget

Unchanged: a statement costs the search it pushes.

## Switch

None. These statements were 400s.

## Risks

- Only a flat object is served; deeper objects wait for a recording of the plugin's naming.
