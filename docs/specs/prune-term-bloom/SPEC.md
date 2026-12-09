# Pruning digest: a Bloom filter of a low-cardinality field's terms

## Serves

[search-shard-pruning](../search-shard-pruning/SPEC.md) (ADR 0109) and [prune-field-bounds](../prune-field-bounds/SPEC.md). Keyword min/max excludes a shard only when the queried term is outside `[min, max]`; a term between them still opens every shard. For fields with few distinct values per commit (tenant id, region, status, log level, a daily index's service name) exact membership prunes what bounds cannot. Idea from Infino's manifest (per-file Bloom filters and term ranges that route a query to files) and Hierarchical BM25's term-based group selection; it is the "text bounds" item ADR 0109 left out.

## Change

1. **Manifest key `field_blooms`** (new top-level key beside `digest` and `field_bounds`; Java's `CommitManifest.parse` skips unknown keys, so Java readers and writers are untouched and a Java republish drops it). Per indexed `keyword` or `text` field whose terms across the commit's segments number at most `MAX_BLOOM_TERMS` (default 256): `{"n": distinct, "bits": m, "k": hashes, "b": base64 bits}` from lucene-codecs' `FuzzySet` hashing (no new hash code; the filter is rebuilt in the reader from `bits`/`k`). Fields past the term cap, or past the total `MAX_BLOOMS_BYTES` (2 KiB, fields added in name order, never truncated), have no entry (a "maybe"). Sizes follow lucene-rust's `FuzzySet::create_optimal_set` (usable sizes `2^n-1` bits, optimal bits doubled): 256 terms at 1% is 4,095 bits, about 512 bytes raw and about 700 as base64 JSON, with a real false-positive rate near 4e-4; so about two fields at the cap fit in 2 KiB, more when fields are small. Fields fill the budget smallest term count first. The register can grow by `field_bounds`' 2 KiB plus this 2 KiB, 4 KiB in all, stated in AC-5. The JSON carries a hash tag (`"h":"mm3"`) and a golden test pins a known term set to its exact bytes, because the hash lives in a pinned dependency and a silent change would give false negatives for old manifests. `oss-format` has no lucene dependency: the filter is stored as raw words plus `k` and rebuilt in the reader with `FuzzySet`'s deserialize; `PruningDigest::union` and the `has_no_fields` write gate handle blooms (a union drops them).
2. **Writer** builds it with the numeric digest at publish from the segments' terms metadata: the sum of `Terms::size()` over segments is an upper bound read first (a field with -1, over the cap, or zero terms gets no entry); only fields under the cap are enumerated, in memory, one pass, and the distinct count is re-checked after. The filter is always rebuilt from the commit's own segments, never carried from a previous manifest. The fields in scope are the `keyword` and `text` leaves in `NAMED_AS_MAPPED`; `boolean`/`ip` do not lower to `Term` and are out. Deleted documents' terms stay in until a merge drops them, so the filter only ever widens (same rule as the bounds). Written always (bounded bytes, no request, measured in VERIFIED); judging stays behind `serverless.search.prune.enabled`.
3. **Judge** (`oss-reader::prune_judge`), `MUST`/`FILTER` paths only: a lowered `Term` or `TermInSet` on a field with a filter is excluded when no term can be in the filter (any false positive keeps the shard); a `match` with `operator: and` already lowers to `MUST` terms and needs only the `Term` arm; a `should` list with `minimum_should_match >= should.len()` is new judge logic (treated as required, tested through the real lowering); synonym and graph lowerings stay "maybe"; `should`, `must_not`, prefix, wildcard, regexp, fuzzy, phrase, case-insensitive automata and normalized fields stay "maybe". The judge tests the lowered `Term` bytes, which `to_lucene` already analysed, against the filter: exact for any analyzer, so no analyzer rule is needed.

## Acceptance criteria

- AC-1: encode/parse round-trip; a manifest without the key, with an unknown key inside, with a malformed `b`/`bits`/`k`, or with a non-power-of-two size parses to "no filter for that field" (never an error); a Java-recorded manifest is byte-identical after decode then encode.
- AC-2: property test: for random term sets up to the cap, every member of the set (and every term of every segment, deleted docs included) passes the filter after encode, parse and rebuild (no false negative, ever); the measured false-positive rate on 100,000 absent terms is within 2x of the designed 1% and written in VERIFIED.
- AC-3: judging through the real lowering: a keyword `term` between min and max but absent from the filter excludes; present keeps; `terms` excludes only when all are absent; `match` and-semantics on a text field excludes when one analyzed term is absent; `should`/`must_not`/`prefix`/`wildcard`/`regexp`/`fuzzy`/phrase/`case_insensitive`/normalizer fields never exclude; a field over the cap or over the byte budget never excludes; nested leaves by dotted name.
- AC-4: with `serverless.search.prune.enabled` on, an alias search over N single-shard daily indexes whose `term` filter on a low-cardinality field matches one opens one shard and reports `skipped` N-1; hits equal the switch-off answer; a shard whose commit predates the key is judged as before.
- AC-5: size: the register of an index with 6 capped fields is measured before and after; the growth is stated in VERIFIED and never exceeds the 4 KiB total with the bounds; no request is added (`search.prune.ruled_out.requests` and the other prune rows are unchanged, enforced).
- AC-7: the filter covers the commit only; safety rests on the existing verified-digest and quiet-head rule: a shard whose head names an owner or writer is never skipped by a bloom, a term written after the commit is found, and a segment added between publishes (as by a Java node) puts its terms in the next filter. A term that exists only in a deleted document, a second segment, a multi-field (`f.keyword`) or a `copy_to` target is covered. The ADR 0109 amendment records that a brand-new term inside the keep window is skipped by a bloom as a new keyword outside the bounds is, within `keep_millis`.
- AC-8: parse hardening: decoded bytes bounded by the budget, `k` in 1..=32, size `2^n-1` with a matching word count, a base64 length that does not match the size, an unknown hash tag: each gives no filter for that field, never an error; with `bloom_max_terms` 0 the manifest is byte-identical to today's; publish CPU of 20 fields over 10 segments is measured and written in VERIFIED.
- AC-6: the cap is a persisted cluster setting (`serverless.search.prune.bloom_max_terms`, default 256, 0..=512, 0 turns writing off; registry entry with doc string and bounds and a row in the registry test, dynamic, read by the writer at each publish and passed to `Shard::pruning_digest`), not env, both modes (0 and 256) tested; a cluster with 0 behaves exactly as before this change.

## Test plan

Seen red first: AC-3/4 fail today (term between bounds is not excluded). AC-2 is the guard against the one dangerous bug (a lost term prunes a shard that holds hits).

## S3 request budget

No new GET, PUT, LIST or HEAD. The register read where it is already read grows by at most 2 KiB. Saved: each pruned cold shard avoids its opening reads, as the bounds do. Idle: 0. CPU: at publish, one terms-metadata read per field and one enumeration of at most 256 terms for each capped field; at judge, a hash and a bit test per clause.

## Memory

The kept digest in the prune cache (bounded at 8 MiB) grows by the filter bytes; stated and tested with the cache's bound. No new cache of the register read.

## Switch

Writing is on by default only if AC-8's measured publish CPU and AC-5's register growth are within the repo's bar (otherwise default 0); no request, bounded bytes, `bloom_max_terms` 0 disables it; judging stays behind the existing `serverless.search.prune.enabled`, off by default as ADR 0109 decided.

## Risks

A false negative would hide hits: AC-2 plus the "only widens" rule. No new gate is added, so no planted-violation selftest row; AC-2's property test is a test, not a gate.

## Amendments made while building

- The filter's hash is a crate-local FNV-1a with a splitmix finaliser, tagged `fnv1`, k = 8, 16 bits a term rounded up to a power of two (256 terms: 4,096 bits, 512 bytes raw, about 700 as JSON), not `FuzzySet`: `oss-format` has no Lucene dependency, and a golden test pins the exact bytes (checked against an independent Python implementation).
- `bloom_max_terms` is dynamic: the cluster settings follower sets a cell the next publish reads (`apply_bloom_cap` in `boot/follow.rs`); the node-start value comes from the register.
- The `should` list with `minimum_should_match >= should.len()` judgement is not built; the common `term`/`terms`/`match and` paths are.
- A field with a `normalizer` is not special-cased: the mapping refuses `normalizer` today, so no such field can reach the writer.
- The cap is 512 terms at most: a 512-term filter is 1 KiB raw (about 1.4 KB as JSON); more would never fit the 2 KiB budget. A field also stops enumerating past 64 KiB of term bytes.
- The knob is registered through `moved()` (the register is its only layer; the placeholder variable is warned about and ignored).
