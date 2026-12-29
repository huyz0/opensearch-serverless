# Percolator: percolating an indexed document

## Serves

Slice 4 of [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md). It follows [query-percolate](../query-percolate/SPEC.md). Invariants: I-13 (REST matches OpenSearch), ADR 0004 (bounded memory), and the S3 cost rules.

## Change

`percolate` takes `index`, `id`, `routing`, `preference` and `version` in place of `document` or `documents`, as `PercolateQueryBuilder` does (modules/percolator, OpenSearch 3.10.0). Java's `doRewrite` reads the document on the coordinating node with a get before any shard runs. The document's `_source` is then percolated as if it were given inline.

The port reads it the way a `terms` lookup reads its document ([query-terms-lookup](../query-terms-lookup/SPEC.md)):

- **Two parses.** The first parse notes each indexed document. The documents are read, each distinct (`index`, `id`, `routing`, `version`) once. The second parse takes their sources in the same order. At most 1,024 indexed documents a request.
- **The get** is the node's realtime get from the shard's owner (`DocSource::document`), which also gives the version. `preference` is read and changes nothing: every read here is the owner's.
- **Refusals, as `doRewrite` and the get word them:**
  - Before the get, `GetRequest.validate`: an empty `id`, or a `version` that is neither above 0 nor -3, gives 400, `action_request_validation_exception`, `Validation Failed: 1: id is missing;` or `...illegal version value [<v>] for version type [INTERNAL];`, numbered as Java numbers them. A `version` of -3 (`Versions.MATCH_ANY`) reads whatever version is there.
  - A missing document: 404, `resource_not_found_exception`, `indexed document [<index>/<id>] couldn't be found`.
  - A `version` other than the document's: 409, `version_conflict_engine_exception`, `[<id>]: version conflict, current version [<v>] is different than the one provided [<w>]`.
  - An empty source: 400, `illegal_argument_exception`, `indexed document [<index>/<id>] source disabled`. The index API cannot disable `_source` here, so only a host that returns an empty source reaches this.
  - `id` without `index`: `x_content_parse_exception`, `Failed to build [percolate] after last required field arrived`, caused by `[index] is a required argument`, before any read.
  - Where `terms` lookups are refused (the security plugin on, or no document reads), an indexed percolate is refused as unsupported, with no read.
  - Routes that parse without a host (`_msearch`, templates, scroll) refuse an indexed percolate as unsupported. `_validate/query` answers a refused get as `valid: false`, where Java fails the request.
- **Memory.** Each document's source is charged to the request's body reservation while the request holds it, and a repeated document's copy too.
- **Differs:** the refusals carry Java's type, reason and status, not the index and shard metadata that `version_conflict_engine_exception` carries.

## Acceptance criteria

- AC-1: a percolate of an indexed document finds what the same source given inline finds, read realtime (before a refresh), with `routing`, `version` and `preference` accepted.
- AC-2: a missing document, a version conflict and an empty source are refused with Java's status, type and reason; `id` without `index`, or a `version` that is not a number, is refused before any read; an empty `id` or a version the get does not take is refused with Java's validation failure and no read, and -3 reads any version.
- AC-4: with the security plugin on, an indexed percolate is refused and nothing is read.
- AC-3: the same document named twice in one request is read once, and each copy is charged.

## Test plan

- `crates/search/src/dsl/queries/percolate_indexed_tests.rs`: the parse over a counting host, for AC-1 to AC-3.
- `crates/node/tests/it/percolate_indexed.rs`: through REST, a real writer and the node's get, for AC-1 and AC-2.
- `crates/node/tests/it/search_terms_lookup.rs`: a node with the security plugin and a counting document source, for AC-4.

## S3 request budget

- **Search:** one document get a distinct indexed document, before the search, as a `terms` lookup takes. The search itself is unchanged.
- **Index time and idle:** none.

## Switch

None: new behaviour that only a percolate naming `index` and `id` reaches, refused until now.
