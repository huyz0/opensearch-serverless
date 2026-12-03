# Field and query: percolator, percolate

## Serves

Query DSL breadth against the Java shell, which ships the `percolator` module; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules. The design is [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md).

## Change

`oss-doc` maps the `percolator` field type, ported from `PercolatorFieldMapper` (modules/percolator) at OpenSearch 3.10.0:

- The mapping takes `meta` and nothing else, and is written back as `{"type":"percolator"}`.
- A document's value is a query. It is read whole and handed to a `PercolatorAnalyzer` (`oss_doc::document`) with the index mapping. The analyzer's refusal fails the document, wrapped in `failed to parse`, as `DocumentParser` wraps the mapper's exception.
- A second query in one document is refused with Java's message, and so is a value that is not an object (`null`, a string, a number): `[_na] query malformed, must start with start_object`.
- `has_child` and `has_parent` are refused, at the top or inside `bool`, `constant_score`, `function_score`, `boosting` and `dis_max`, as `PercolatorFieldMapper.verifyQuery` refuses them.
- An accepted query is indexed as `PercolatorFieldMapper.processQuery` indexes a query whose terms it does not extract: one term, `failed`, in `<field>.extraction_result`, docs only, no norms and no doc values, with nothing in `_field_names`. The query itself stays in `_source`.
- The writer's parse (`document::parse_checked`) takes how a percolator value is treated:
  - checked by the analyzer;
  - refused, on a writer built without the reader, so no query is indexed unchecked; such a node already refuses the mapping (`ParseOptions::percolator`), so this only guards a mapping loaded from a descriptor;
  - trusted, for a replay of the writer's own log.
  The reader's overlay (`document::parse`) trusts the documents that the writer accepted.

A mapping with a percolator field is accepted only where `ParseOptions::percolator` is on: a node built with the reader. A node built without it refuses the mapping as unsupported, as ADR 0112 decides. A dynamic template of type `percolator` is refused on every node, as an unsupported template. A stored mapping loads on any node. `_source` cannot be disabled or filtered on any index (the root option `_source` is refused), so the queries can always be verified from it.

`oss-node` implements the analyzer for the writer (`crates/node/src/writer/percolator_check.rs`), in a build that includes the reader. The query is parsed as a search body's `query` and built against the index mapping with the reader's query builder. The reader's form of the mapping is kept between documents of one shard. A field an extension analyses is read with the index's pins, its text as no tokens: the check keeps only whether the query builds, and the reader verifies the query with the field's own module.

## Acceptance criteria

- AC-1: a mapping with a percolator field is accepted and written back as Java writes it, `meta` included. An unknown parameter is refused with Java's message. A node without the reader refuses the mapping as unsupported, a stored one loads, and `_source` disabled is refused.
- AC-2: a document with a query that the reader builds is indexed. Its query is in `_source`, and `failed` is the one term of `<field>.extraction_result`, docs only, without doc values, and nothing goes in `_field_names`. Each of these is refused with `mapper_parsing_exception` `failed to parse`, caused by the reader's exception:
  - an unknown query, or a value that is not a query object;
  - a value the field cannot take, such as a word for a `long`;
  - a `terms` lookup;
  - `has_child` or `has_parent`, at the top or nested in a compound query, with `illegal_argument_exception`;
  - a value that is not an object, with `parsing_exception`.
  A second query in one document is refused with `a document can only contain one percolator query`. A shard without the analyzer refuses a percolator value as unsupported. A replay indexes a logged percolator value unchecked on a shard with or without an analyzer. The reader's overlay indexes the writer's accepted documents unchecked. A query over a field an extension analyses is accepted.

## Test plan

- AC-1 and AC-2 are covered by `crates/doc/tests/percolator.rs`, `crates/node/src/writer/percolator_check_tests.rs`, `crates/writer/tests/it/shard_percolator.rs` and `crates/node/tests/percolator.rs`.
- Each test was red before its code, with the field type refused as unsupported. Planted faults turned them red again:
  - skipping the analyzer;
  - indexing a different term;
  - not calling `verify` (the `has_child` test);
  - accepting a percolator mapping on every node, and a non-object value (the doc tests);
  - replay with the refusing policy, and a shard without an analyzer trusting (the shard tests).

## S3 request budget

None. A document's postings grow by one term, in the segment blob it is already in. The check reads nothing. Idle: 0.

## Switch

None. A field type that was refused is now indexed as OpenSearch indexes it.

## Risks

- Memory: the query value is read once, bounded by the document's bytes. Each shard keeps the reader's form of one mapping.
- CPU: the mapping is written to JSON once for each document that has a percolator value, so it can be compared with the kept one. Documents without one pay nothing.

Differs from OpenSearch:
- No terms are extracted, so every stored query is a candidate of a percolate query. Extracting them is the next slice of ADR 0112.
- `query_builder_field` is not written, so a Java reader does not percolate documents that the Rust writer indexed (ADR 0112).
- A query on an unmapped field is built as a search builds it, matching nothing. Java refuses it at index time unless `index.percolator.map_unmapped_fields_as_text` is set, and that setting is not read. ADR 0112's amendment moves the refusal to slice 2.
- A query the reader does not serve is refused at index time, where Java accepts it.
- A query that reads another document is refused (`terms` lookup, `wrapper`; an indexed shape is refused as unsupported by the reader). Java fetches it once at index time and stores the rewritten query.
- A stored script named by `id` is resolved when the query is checked, and will be again when it is verified, so a later change to the stored script changes what the stored query matches. Java stores the query rewritten at index time. ADR 0112 refuses scripts by id; the refusal comes with the reader's verification in slice 1b.
- `_termvectors` of an artificial document reads a percolator value unchecked: nothing is indexed from it.
- The refusal body has no `line` and `col` for a `parsing_exception`, because the writer's error carries a type, a reason and a cause only.
