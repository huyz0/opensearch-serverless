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

The reader serves the `percolate` query (`crates/search/src/dsl/queries/percolate.rs`, `crates/search/src/percolate.rs`), ported from `PercolateQueryBuilder` and `PercolateQuery` at 3.10.0:

- The body takes `field`, one of `document` or `documents` (an array of objects, or one object as `ObjectParser.parseArray` takes it), `name`, `boost` and `_name`, with `ConstructingObjectParser`'s messages. `index`, `id`, `routing`, `preference` and `version` (percolating an indexed document) are served by slice 4 ([query-percolate-indexed](../query-percolate-indexed/SPEC.md)).
- `doToQuery`'s checks: `no document to percolate` for an empty `documents`, then `field [<f>] does not exist`, and `expected field [<f>] to be of type [percolator], but is of type [<t>]`.
- Before the query tree is built, as a top-k `knn` is, the given documents are indexed in one in-memory segment with `oss_doc`, as the writer would index them (`_temp_id`). Every live stored query of the segments the search reads is a candidate, since slice 1 extracts no terms: the postings of `failed` in `<field>.extraction_result`, a segment at a time. The chunks of a segment's candidates' stored fields are announced first, as the fetch phase announces its hits', so they arrive as one batch. Each candidate's `_source` is then read, its query taken from the field, parsed and built against the mapping, and run over the in-memory segment. A candidate matches when the query matches one of the documents. Its score is the stored query's best score over the documents, as `PercolateQuery` scores it with scores needed, times the query's `boost`. Several documents, or a document with nested objects, exclude the nested documents from the match, as `excludeNestedDocuments` does.
- The answer is a fixed set of shard documents and scores (`DocAndScoreQuery`), so the percolate query composes with `bool`, `constant_score`, `dis_max`, `function_score` and `nested` like a top-k `knn`. A path that does not run the pass first (for example `_count`) refuses the query as unsupported; `_explain` refuses it before the pass runs.
- The bytes the pass holds are reserved with the search's hits (`search::hits_bytes`): for each percolate query, the in-memory segment's estimate (`overlay::estimate_bytes`) and 72 bytes a shard document for the candidates, their prefetch and the matches, counted with the growth of each list.

## Acceptance criteria

- AC-1: a mapping with a percolator field is accepted and written back as Java writes it, `meta` included. An unknown parameter is refused with Java's message. A node without the reader refuses the mapping as unsupported, a stored one loads, and `_source` disabled is refused.
- AC-2: a document with a query that the reader builds is indexed. Its query is in `_source`. A query nothing is extracted from has `failed` as the one term of `<field>.extraction_result`, docs only, without doc values, and nothing goes in `_field_names`; what an extracted query indexes is [query-percolate-extract](../query-percolate-extract/SPEC.md) AC-5. Each of these is refused with `mapper_parsing_exception` `failed to parse`, caused by the reader's exception:
  - an unknown query, or a value that is not a query object;
  - a value the field cannot take, such as a word for a `long`;
  - a `terms` lookup;
  - `has_child` or `has_parent`, at the top or nested in a compound query, with `illegal_argument_exception`;
  - a value that is not an object, with `parsing_exception`.
  A second query in one document is refused with `a document can only contain one percolator query`. A shard without the analyzer refuses a percolator value as unsupported. A replay indexes a logged percolator value unchecked on a shard with or without an analyzer. The reader's overlay indexes the writer's accepted documents unchecked. A query over a field an extension analyses is accepted.
- AC-3: a `percolate` body parses as Java parses it: `field` required (`Required [field]`), exactly one of `document`, `documents` or `id` (`Required one of fields [document, documents, id], but none were specified.`, `The following fields are not allowed together: [document, documents]`), `document` an object, `documents` an array of objects or one object, and `name`, `boost` and `_name` read. `id` and the other indexed-document keys are refused as unsupported; each must be a string (`version` a number), or it is refused with Java's `doesn't support values of type` message.
- AC-4: on a field the mapping lacks, or one that is not a percolator, the search fails with Java's `query_shard_exception` message, and an empty `documents` with `no document to percolate`. `_explain` refuses the query without running it.
- AC-5: a search with `percolate` returns exactly the stored queries that match the document, or any of the documents, live documents only, each scored as the stored query's best score over the documents times the boost (BM25 over the one document, exactly). It composes inside `bool` with another query, and under `constant_score`. The stored queries' sources are read in one batch of ranged reads, not one a stored query. The search reserves the pass's bytes. A stored query over a nested object matches as Java's multi-document searcher matches it.

## Test plan

- AC-3 is covered by `crates/search/src/dsl/queries/percolate_tests.rs`, and AC-4 and AC-5 by `crates/node/tests/it/percolate.rs` over a real writer and reader. `crates/search/src/percolate_tests.rs` covers the reservation. Planted faults turned the tests red: leaving nested documents in the match, scoring every match 1, skipping the prefetch (11 ranged reads for 400 stored queries, against 1), dropping the `no document to percolate` or `_explain` refusal, and counting a byte instead of 72 a document.
- AC-1 and AC-2 are covered by `crates/doc/tests/it/percolator.rs`, `crates/node/src/writer/percolator_check_tests.rs`, `crates/shard-engine/tests/it/shard_percolator.rs` and `crates/node/tests/it/percolator.rs`.
- Each test was red before its code, with the field type refused as unsupported. Planted faults turned them red again:
  - skipping the analyzer;
  - indexing a different term;
  - not calling `verify` (the `has_child` test);
  - accepting a percolator mapping on every node, and a non-object value (the doc tests);
  - replay with the refusing policy, and a shard without an analyzer trusting (the shard tests).

## S3 request budget

None. A document's postings grow by one term, in the segment blob it is already in. The check reads nothing. Idle: 0.

A percolate search reads the `_source` of each stored query from the stored fields of segments the reader has open, through the shard's cache. Each segment's candidates are prefetched together, as the fetch phase prefetches its hits, so a cold segment costs one batch of ranged reads, not one a stored query: the end-to-end test read 400 stored queries over many chunks with one ranged GET, and allows two. Its requests scale with the stored-field bytes of the percolator index, not with the stored queries or the documents given. Slice 2's extraction narrows the candidates.

## Switch

None. A field type that was refused is now indexed as OpenSearch indexes it.

## Risks

- Memory: the query value is read once, bounded by the document's bytes. A percolate search holds the given documents' in-memory segment, one segment's candidate numbers, one stored query's source and built query at a time, and one entry a match. The segment and the per-document entries are reserved with the search's hits before it runs. Each shard keeps the reader's form of one mapping.
- CPU: each candidate reopens the in-memory segment's readers and norms, and is scored even in a filter context, where Java only matches it; slice 2's extraction cuts the candidates first.
- Requests: a segment's candidates are prefetched at once; where their chunks exceed the shard's cache, the earlier ones are evicted before they are read and read again one at a time. Slice 2's extraction narrows the candidates; batching the prefetch by cache share is the fix if it does not.
- A stored query the current reader no longer parses or builds fails every percolate search of its index, as Java fails the shard; the source is re-parsed by the reader that serves the search.
- CPU: the mapping is written to JSON once for each document that has a percolator value, so it can be compared with the kept one. Documents without one pay nothing.

Differs from OpenSearch:
- A percolate request costs a parse, a build and an in-memory search per stored query until terms are extracted (slice 2).
- An empty `documents` is refused with Java's `illegal_state_exception` message, as a 400 where Java answers 500.
- `_search` with `explain` refuses the query as `a range or other points query`, the message of the fixed set it is built as.
- Hits carry `fields._percolator_document_slot` and `name` names it ([query-percolate-slots](../query-percolate-slots/SPEC.md)); highlighting the given documents with each hit's stored query follows Java ([query-percolate-highlight](../query-percolate-highlight/SPEC.md)).
- No terms are extracted, so every stored query is a candidate of a percolate query. Extracting them is the next slice of ADR 0112.
- `query_builder_field` is not written, so a Java reader does not percolate documents that the Rust writer indexed (ADR 0112).
- A query on an unmapped field is refused at index time with Java's message, or read as text under `index.percolator.map_unmapped_fields_as_text`, as in Java ([query-percolate-extract](../query-percolate-extract/SPEC.md) part D). With the setting off, verification at search time stays lenient, so a stored query an earlier version accepted still runs, matching nothing on that field; Java is strict there too.
- A query the reader does not serve is refused at index time, where Java accepts it.
- A query that reads another document is refused (`terms` lookup, `wrapper`; an indexed shape is refused as unsupported by the reader). Java fetches it once at index time and stores the rewritten query.
- A stored script named by `id` is refused at index time (`illegal_argument_exception`), wherever the stored query names one. Java stores the query rewritten at index time; verifying from `_source` would read the script again at every search (ADR 0112).
- `_termvectors` of an artificial document reads a percolator value unchecked: nothing is indexed from it.
- The refusal body has no `line` and `col` for a `parsing_exception`, because the writer's error carries a type, a reason and a cause only.
