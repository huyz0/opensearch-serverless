# Field and query: join, parent_id

## Serves

Query DSL breadth against the Java shell, which ships the `parent-join` module; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules.

## Change

`oss-doc` maps and indexes the `join` field type, ported from `ParentJoinFieldMapper`, `ParentIdFieldMapper` and `MetaJoinFieldMapper` (modules/parent-join) at OpenSearch 3.10.0:

- The mapping takes `eager_global_ordinals` (default true) and `relations` (each parent to one child or an array of children), and nothing else. It is written back with both, a single child as a string and several in the order Java's `HashSet` iterates them.
- It is refused inside an object or as a multi-field, with a child under two parents, and as a second join field (`_parent_join` defined twice). An update may not remove a parent or a child, turn a child into a parent or a parent into a child.
- A document's value is a relation name, or `{"name": ..., "parent": ...}` (the parent a string or a number). The field indexes the name as one untokenized term with sorted doc values. A child also indexes its parent's id, and a parent its own `_id`, in the same way in `<field>#<parent name>`. Nothing goes in `_field_names`.
- An unknown name, a child without `parent`, a child written without routing, and a value of another shape are refused with Java's messages. Routing is checked where the writer has it (`document::parse_routed`); the reader's overlay re-reads documents that the writer accepted.

`oss-reader` reads the join field from the mapping. It serves the `parent_id` query (`crates/search/src/dsl/queries/parent_id.rs`), ported from `ParentIdQueryBuilder` at 3.10.0: a term query on the child's parent-id field, with the child's relation name as a filter on the join field. It takes `type`, `id`, `ignore_unmapped`, `boost` and `_name`. The join field and its parent-id fields are searched as untokenized string fields (`term`, `terms`, `exists`).

## Acceptance criteria

- AC-1: a mapping with a join field is accepted and written back as Java writes it. An unsupported parameter, a join field inside an object, a child under two parents and a second join field are refused with Java's messages. So are an update that removes a parent or a child, or turns one into the other.
- AC-2: a parent document indexes its relation name in the join field and its `_id` in `<field>#<name>`. A child indexes its name and its parent's id (a string or a number) in `<field>#<parent name>`. All are single terms with sorted doc values and no `_field_names` term. An unknown name, a missing `parent`, a missing routing, an unknown key and a value that is neither a string nor an object are refused with Java's messages.
- AC-3: `parent_id` matches exactly the children of the named type whose parent has the given id, scored as Java's BM25 term query on the parent-id field, times `boost`. With no join field, or a type that is not a child, it is refused with Java's messages, or matches nothing under `ignore_unmapped: true`. An unknown key is refused with Java's message.
- AC-4: `term` on the join field matches the documents of that relation; `exists` on it matches every document with a relation.

## Test plan

AC-1 and AC-2 by `crates/doc/tests/it/join.rs`; AC-3 and AC-4 by `crates/search/src/dsl/queries/parent_id_tests.rs` and `crates/node/tests/it/join.rs`. Each red before its code: the field type was refused as not supported, and the query was unknown.

## S3 request budget

None: a document's postings grow by two or three terms, in the segment blob it is already in. The query reads the postings of two terms in segments the search already opens. Idle: 0.

## Switch

None: a field type and a query that were refused are now served as OpenSearch serves them.

## Risks

Memory: two or three terms and doc values a document, bounded by its bytes; the query holds two terms.

Differs from OpenSearch:
- `has_child` and `has_parent` came later ([join-queries](../join-queries/SPEC.md)); the `parent` and `children` aggregations and inner hits on a join field stay refused.
- A second value for the join field in one document is refused while the document is read, with Lucene's message, wrapped in `failed to parse`. Java refuses it while indexing, unwrapped.
- A nested object inside a `{"name":..,"parent":..}` value is skipped. Java's loop reads it as part of the value and then fails on the rest of the document.
- `index.allow_expensive_queries` is not read: the reader has no such setting.
- A join field on an index with `routing_partition_size` is accepted; Java refuses it (`cannot create join field [...] for the partitioned index [...]`). The check belongs to index creation ([join-queries](../join-queries/SPEC.md)).
- A `copy_to` into a join field is refused as unsupported; Java parses the copied value as a relation name.
- Two mappings whose `relations` list the same parents in another order compare unequal.
