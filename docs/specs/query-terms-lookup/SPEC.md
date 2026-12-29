# Query: the `terms` lookup

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads a `terms` query whose values come from another document (`crates/search/src/dsl/queries/terms_lookup.rs`), ported from `TermsLookup`'s parser, the lookup branch of `TermsQueryBuilder.fromXContent`, `TermsQueryBuilder.fetch` for a lookup by `id`, and `XContentMapValues.extractRawValues` over the source its get filters to the path, at OpenSearch 3.10.0.

OpenSearch reads the document while the request is rewritten on the coordinating node, after the whole body is parsed and before any shard sees it. Here a body holding a lookup is parsed twice (`SearchSource::parse_hosted`): the first parse notes each lookup and refuses a malformed body before any document is read; the documents are read, each distinct lookup once, through the parse's host; the second parse takes their values in the same order, so every shard runs a plain `terms` query (and its 65,536-term limit). A body without a lookup is parsed once, as before.

The parse hook of the `wrapper` query becomes `ParseHost` (renamed from `Reserve`), which also reads a document's `_source`. On a node that serves gets, `crates/node/src/search_body.rs` reads it through `GetService` as a realtime get from the shard's owner (`DocSource`, installed in `assemble.rs`), on `_search`, `_count`, `_validate/query` and searches of several indexes. The looked-up source and its recording are charged to the request body's pool while its values are read and given back after; the values are charged while the request holds them. A missing document or an empty source gives no values (the query matches nothing); a failed get (an unknown index, a missing routing) is the request's answer, as OpenSearch's search answers it.

The values are read from the source as the get's source filter (`XContentMapValues.filter`, the path as its one include) leaves it for `extractRawValues` (`terms_lookup_values.rs`), without building a filtered copy: an entry survives when the path's automaton accepts its key (the whole value is kept, a null too) or when it is an object or array keeping something; a dotted path walks the surviving objects and arrays, nulls are skipped, a key holding dots stands for the path pieces it spells (the shortest surviving, non-null one wins, and the last of a repeated key), and a scalar counts only at the path's end.

Not in this change: a lookup by `query` (OpenSearch 3.x runs a search of the lookup index; refused as not served), `store: true` (stored fields; refused), a lookup under the security plugin (each document read would need its own authorisation and document-level filter; refused, fail closed), a lookup in `_msearch`, templates, async search and the forwarded shard search (no host; refused as before), a looked-up source over 4 MiB of recorded tokens or not JSON (refused), and more than 1,024 distinct lookups in one request (refused). Numbers are taken as written in the source, as body values are.

## Acceptance criteria

- AC-1: a lookup's `index`, `id`, `path` and `routing` are read, and it refuses as `TermsLookup`'s parser does: an unknown field (with the suggestion), a value of the wrong type, a missing `index` or `path` (`Required [..]`), neither or both of `id` and `query` (the build failure wrapping the constructor's message, raised as the fourth argument arrives), and a `store` that is not a boolean.
- AC-2: the `terms` query takes the values of the document the lookup names, read with its routing and path; a missing document or empty source gives none; a lookup by `query`, with `store: true`, or in a parse with no host is refused.
- AC-3: a body refused anywhere after its lookup reads no document; each distinct lookup is read once and its values reach every `terms` that names it, in order; a lookup inside a `wrapper` is read; a failed get or a refused charge fails the request, giving back what it charged; a request reads at most 1,024 distinct lookups, and repeats of one are one read.
- AC-4: values are read as `extractRawValues` reads the filtered source: nested objects and arrays, nulls skipped, dotted keys, the shortest key the filter keeps (a shorter scalar, empty object or array, or object without the path does not hide a longer dotted key; a null at the path's end keeps its parent), the last repeated key, scalars only at the path's end, and the path split as Java's `split` splits it; a source that is not JSON or too large is refused.
- AC-5: over REST on an index of three shards, a lookup of a document its index has not refreshed matches the documents holding its values; a lookup of a missing document matches none; a lookup of an unknown index answers OpenSearch's 404 `index_not_found_exception`; a node that reads no documents refuses a lookup, and a node under the security plugin refuses it.

## Test plan

AC-1 to AC-4 by `crates/search/src/dsl/queries/terms_lookup_tests.rs` with a document-holding `ParseHost` that counts its gets and charges (red before the lookup was wired into `terms`: 11 of 14 failed with "the [terms] lookup is not supported"). AC-5 by `crates/node/tests/it/terms_lookup.rs` on a real node over the emulator (red with the document source not installed: "the [terms] lookup here is not supported"), `crates/node/tests/it/search_terms_lookup.rs`, and `terms_lookups_read_the_installed_documents_unless_security_is_on` in `crates/node/src/search_tests.rs`.

## S3 request budget

A request with lookups makes one realtime get per distinct lookup, on the shard owner, as the `GET /{index}/_doc/{id}` API makes it: from the writer's held documents and its open segments through the page cache, with no LIST, HEAD or PUT. The search itself is unchanged. A request without a lookup is unchanged (one parse). Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it. The second parse runs only for bodies holding a lookup, which were refused before; the cost of the get is what OpenSearch's rewrite pays.

## Risks

A lookup reads the document at parse time on the coordinating node, before the request's search permit is granted for its index; a request is refused before any read when its body is malformed. The value conversion takes numbers as written (`1e3` stays `1e3` and `1.50` stays `1.50`, where Java's map would print `1000.0` and `1.5`): a numeric field parses either the same way, a keyword field holding such a number would see a different term. The source filter's include is read literally, so a path holding `*` is not a wildcard as it is to the get's filter. `_validate/query` answers a failed lookup get (a missing routing, an unreachable owner) with that error, where OpenSearch answers `valid: false` for every failure but a missing or closed index. The gets run one after another while the body is parsed; OpenSearch runs a rewrite's fetches concurrently.

Reviews: two independent reviews agreed the two-phase parse cannot take answers out of order (nothing at parse time branches on a `terms` query's values; every sub-query is parsed once on the same cursor) and that the security refusal closes every path that reads a body with a host. Both found that a shorter dotted key the source filter drops hid a longer one; fixed here, with the cases added to AC-4. One counted the lookup bound over repeats; it now counts distinct lookups.
