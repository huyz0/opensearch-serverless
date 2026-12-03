# 0112: Percolator queries are analysed at index time through an injected analyser

**Status:** Accepted

## Context

The `percolate` query matches a given document against queries stored in a `percolator` field. In OpenSearch (`modules/percolator` at 3.10.0) the work is split. At index time, `PercolatorFieldMapper.parse` parses the stored query against the index mapping, refuses an invalid one (failing the index request), runs a fetching rewrite (terms lookups, indexed shapes), stores the rewritten query in `query_builder_field` (a `StreamOutput` serialisation of the query builder), and indexes what `QueryAnalyzer` extracts: `field\0term` keywords in `extracted_terms`, ranges in `range_field`, `extraction_result` (`complete`, `partial` or `failed`) and `minimum_should_match_field`. At search time, `PercolateQuery` puts the document in a `MemoryIndex` (several or nested documents go into an in-memory multi-document searcher), narrows the stored queries with a candidate query over the extracted fields (a `CoveringQuery`, or a `TermInSetQuery` when the clause count is too high, ORed with `extraction_result:failed`), and verifies each candidate.

Here the query DSL parser and its Lucene query builder live in the reader, and the reader and the writer never depend on each other. The writer therefore cannot parse a stored query by itself.

Four options were weighed, and two independent design reviews were briefed with the options and the rules, not an answer:

- A: search-time only. Every request parses and verifies every stored query.
- B: move the DSL into a crate both roles depend on. That moves about 19,000 non-test lines plus the reader's mapping, query-builder and failure modules.
- C: a presearcher built per segment on the reader on first use and cached.
- D: index-time analysis through a trait injected into the writer, the way `oss_doc::lucene::ModelLookup` is.

Both reviews picked D and made the same corrections to the brief. Those corrections are folded into the decision below.

## Decision

**D.** A `PercolatorAnalyzer` trait in `oss-doc` takes a stored query and the index mapping. It returns either the refusal Java gives, or the fields to index. `crates/node` implements it with the reader's DSL parser and query builder, and hands it to the writer's indexer, as `ModelLookup` is handed over today.

- **The analyser is a port of OpenSearch's `QueryAnalyzer.java`, not `lucene-monitor`'s.** `lucene-monitor` builds Lucene Monitor's term tree. It has no ranges, no `minimum_should_match` and no complete/partial result, so it cannot fill Java's fields with Java's term selection. A different selection would make a Java reader miss matches on segments Rust wrote. The port lives in the reader, over the reader's built `Clause`, and is checked against fixtures of what Java extracts. `lucene-monitor` stays with document-level alerting.
- **The writer indexes Java's extraction fields**, with Java's names and encodings, so segments either side wrote narrow the same way.
  - The first slice writes `extraction_result=failed` for every query. In Java's format that makes every stored query a candidate, so it is correct before the analyser exists.
  - `range_field` needs an IP `BinaryRange` with the field-name hash prefix (`encodeRange`). It waits until the writer indexes `ip_range`.
  - Until then a query with a range is marked `partial` or `failed`, as Java marks one it cannot narrow.
- **A bad query fails the index request**, with Java's message: an unmapped field, unless `index.percolator.map_unmapped_fields_as_text` is set; an unsupported query; `has_child` or `has_parent`; more than one query in a document.
- **The Rust reader verifies from `_source`, re-parsed, and never reads `query_builder_field`.** `_source` holds the query as written, before the rewrite. So a query that needs fetching is refused at index time: a terms lookup, an indexed shape, or a stored script by id. This is a documented difference. Fetching again at search time would mean a request per candidate per search, which the S3 invariants forbid. A `percolator` mapping on an index whose `_source` is disabled or filtered is refused too.
- **The Rust writer does not write `query_builder_field`.** Writing it means porting Java's versioned `writeNamedWriteable` format for every query builder, a second wire format. When the field is missing, Java's `PercolateQueryBuilder.createStore` returns a null query. A Java reader would then silently match nothing on Rust-written segments for every candidate that needs verification. This mixed-fleet gap goes in [compatibility.md](../compatibility.md). Writing the field is a separate decision if a mixed fleet ever serves percolation.
- **A node built without the reader has no analyser.** It refuses a `percolator` mapping with an unsupported-feature error instead of indexing unvalidated queries.
- **Slices:**
  1. The trait, its node implementation with index-time validation, `extraction_result=failed`, and `percolate` with an inline `document` or `documents`, every candidate verified on a `MemoryIndex`.
  2. The `QueryAnalyzer` port, with the extracted terms, `minimum_should_match` and the covering candidate query.
  3. The verification shortcut for one document.
  4. Percolating an indexed document (`index`/`id`): one read before the search, the same round trip a terms lookup takes.
  5. `_percolator_document_slot` and highlighting.

There is no setting. The feature is new behaviour that only an index with a `percolator` mapping reaches, and it costs no request.

## Amendment: unmapped fields refused in slice 2

Slice 1 accepts a stored query that names an unmapped field and builds it as a search builds it, matching nothing. Refusing it needs a strict field lookup in the reader's query builder, which reads the mapping at about thirty sites. The `QueryAnalyzer` port in slice 2 walks every field of the built query, so the refusal and `index.percolator.map_unmapped_fields_as_text` come with it. Until then the difference is listed in the specification. A query accepted early is not wrong data: it is verified from `_source` like any other, and it matches once the field is mapped.

Corrected when it landed: the refusal is a field mode of the reader's query builder (`QueryContext::unmapped`: lenient for a search, refused or read as text for a stored query), not a walk of the built query, because the built query no longer names a field the builder dropped.

## Consequences

- **Request cost.** No new requests. Extracted terms are ordinary postings in immutable segments, so idle indices stay at zero requests. A percolate request reads candidate documents' `_source` from segments the reader already fetches. With the analyser, its CPU scales with the candidates, not with the number of stored queries.
- **Memory.** The `MemoryIndex` holds the request's documents only, bounded by the request body. Candidates are verified one at a time, so nothing grows with the stored query count.
- **Before the analyser ships**, every stored query is a candidate. A request costs as much as option A until slice 2 ships, and that is stated in the specification.
- **Harder.**
  - The analyser port must agree with Java term for term, held by differential fixtures.
  - Queries that need fetching cannot be stored.
  - A Java reader does not percolate Rust-written segments.
- **Not changed.**
  - The reader and the writer still do not depend on each other.
  - The DSL stays in the reader.
  - `lucene-monitor` keeps its alerting use.

## Alternatives rejected

- **A, search-time only.** Every request parses and verifies every stored query, seconds at a million queries, and bad queries are accepted at index time.
- **B, moving the DSL down.** Same behaviour as D, with a large move of reader code and nothing gained.
- **C, a per-segment presearcher on the reader.** Memory grows with the stored queries. A cold node parses them all again on its first request. Bad queries are accepted at index time.
- **`lucene-monitor`'s analyser for the extraction fields.** It is a different term selection with no ranges or `minimum_should_match`, so a Java reader could miss matches.
- **Writing `query_builder_field` now.** A second wire format covering every query builder, for a mixed fleet nobody runs yet.
