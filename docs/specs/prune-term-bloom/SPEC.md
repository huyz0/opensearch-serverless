# Pruning digest: a Bloom filter of a low-cardinality field's terms

## Serves

[search-shard-pruning](../search-shard-pruning/SPEC.md) (ADR 0109) and [prune-field-bounds](../prune-field-bounds/SPEC.md). Keyword min/max excludes a shard only when the queried term is outside `[min, max]`; a term between them still opens every shard. For fields with few distinct values per commit (tenant id, region, status, log level, a daily index's service name) exact membership prunes what bounds cannot. Idea from Infino's manifest (per-file Bloom filters and term ranges that route a query to files) and Hierarchical BM25's term-based group selection; it is the "text bounds" item ADR 0109 left out.

## Change

1. **Manifest key `field_blooms`** (new top-level key beside `digest` and `field_bounds`; Java's `CommitManifest.parse` skips unknown keys, so Java readers and writers are untouched and a Java republish drops it). Per indexed `keyword` or `text` field whose terms across the commit's segments number at most `MAX_BLOOM_TERMS` (default 256): `{"n": distinct, "bits": m, "k": hashes, "b": base64 bits}` from lucene-codecs' `FuzzySet` hashing (no new hash code; the filter is rebuilt in the reader from `bits`/`k`). Fields past the term cap, or past the total `MAX_BLOOMS_BYTES` (2 KiB, fields added in name order, never truncated), have no entry (a "maybe"). Sized at about 10 bits per term (about 1% false positives), so 256 terms is about 320 bytes: roughly six fields fit.
2. **Writer** builds it with the numeric digest at publish from the segments' terms metadata: the field's term count is read first (no term iteration for fields over the cap); only capped fields are enumerated, in memory, one pass. Deleted documents' terms stay in until a merge drops them, so the filter only ever widens (same rule as the bounds). Written always (bounded bytes, no request, measured in VERIFIED); judging stays behind `serverless.search.prune.enabled`.
3. **Judge** (`oss-reader::prune_judge`), `MUST`/`FILTER` paths only: a lowered `Term` or `TermInSet` on a field with a filter is excluded when no term can be in the filter (any false positive keeps the shard); `match` with `operator: and` or `minimum_should_match` covering all terms, whose analyzed terms are each a `MUST` term, is excluded when any one is absent; `should`, `must_not`, prefix, wildcard, regexp, fuzzy, phrase, case-insensitive automata and normalized fields stay "maybe". The field's analyzer is the one in the cached descriptor, so analyzed text terms are looked up as indexed.

## Acceptance criteria

- AC-1: encode/parse round-trip; a manifest without the key, with an unknown key inside, with a malformed `b`/`bits`/`k`, or with a non-power-of-two size parses to "no filter for that field" (never an error); a Java-recorded manifest is byte-identical after decode then encode.
- AC-2: property test: for random term sets up to the cap, every member of the set (and every term of every segment, deleted docs included) passes the filter after encode, parse and rebuild (no false negative, ever); the measured false-positive rate on 100,000 absent terms is within 2x of the designed 1% and written in VERIFIED.
- AC-3: judging through the real lowering: a keyword `term` between min and max but absent from the filter excludes; present keeps; `terms` excludes only when all are absent; `match` and-semantics on a text field excludes when one analyzed term is absent; `should`/`must_not`/`prefix`/`wildcard`/`regexp`/`fuzzy`/phrase/`case_insensitive`/normalizer fields never exclude; a field over the cap or over the byte budget never excludes; nested leaves by dotted name.
- AC-4: with `serverless.search.prune.enabled` on, an alias search over N single-shard daily indexes whose `term` filter on a low-cardinality field matches one opens one shard and reports `skipped` N-1; hits equal the switch-off answer; a shard whose commit predates the key is judged as before.
- AC-5: size: the register of an index with 6 capped fields is measured before and after; the growth is stated in VERIFIED and never exceeds `MAX_BLOOMS_BYTES`; no request of any kind is added (the request-budget rows are unchanged, enforced).
- AC-6: the cap and the byte budget are persisted settings (`serverless.search.prune.bloom_max_terms`, default 256, 0 turns writing off; registry entry, dynamic, read at publish), not env; a cluster with 0 behaves exactly as before this change.

## Test plan

Seen red first: AC-3/4 fail today (term between bounds is not excluded). AC-2 is the guard against the one dangerous bug (a lost term prunes a shard that holds hits).

## S3 request budget

No new GET, PUT, LIST or HEAD. The register read where it is already read grows by at most 2 KiB. Saved: each pruned cold shard avoids its opening reads, as the bounds do. Idle: 0. CPU: at publish, one terms-metadata read per field and one enumeration of at most 256 terms for each capped field; at judge, a hash and a bit test per clause.

## Switch

Writing is on by default (no request, bounded bytes), `bloom_max_terms` 0 disables it; judging stays behind the existing `serverless.search.prune.enabled`, off by default as ADR 0109 decided.

## Risks

A false negative would hide hits: AC-2 plus the "only widens" rule; a Bloom of analyzed text terms is wrong if the query-time analyzer differs from the index-time one (search analyzer): the judge uses the field's index analyzer chain only when the search analyzer is the same, else "maybe".
