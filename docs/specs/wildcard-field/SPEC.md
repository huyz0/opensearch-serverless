# The `wildcard` field type, on the trigram doc-values format

## Serves

Stock OpenSearch's `wildcard` field (`WildcardFieldMapper`): leading-wildcard and regexp search over long strings (log lines, paths, identifiers) without a term per value. Today the node refuses the type (`OTHER_TYPES`, `oss-doc` `mapping/types.rs`) and the index stays on a Java writer. lucene-rust at the pinned rev already has the format (`Substring90`: LZ4 blocks of 2^shift documents plus a block-level trigram index, in its own `_N_Substring90_0.dvd/.dvm` pair beside the segment's other files) and `ExtendedQuery::Substring`. Two independent reviews (2026-12-08) found the original draft missing the pieces below.

## Change

**A. lucene-rust (the engine owns the read cost and the memory bound), then a rev bump here.**
- L1 range announce: `SubstringQuery`'s scorer announces ranges in at most three batches through the store's `will_need`/prefetch (gram-table probe region, then the candidate grams' postings, then the candidate blocks), instead of one blocking fault per page. Bounded: a pattern with no usable gram (`*a*`, `?`) announces the field's blocks in windows no larger than the page cache's in-flight bound, never the whole file at once.
- L2 memory: `Block` decompression takes a reservation callback (or a byte cap) before `resize`, a hard cap on one block's decompressed bytes (`2^shift` values times the value cap below), and the gram builder at flush/merge reports its size so the node can reserve.
- Tests live in lucene-rust (`substring_field.rs`): same hits as before for every existing case; request count on a counting directory.

**B. Node (`oss-doc`, `oss-writer`, `oss-reader`, settings).**
1. **Gate**: persisted cluster setting `serverless.wildcard.enabled`, default **false**, dynamic. Off: `wildcard` is refused as unsupported exactly as today and the index stays on a Java writer (precedent: `serverless.nested.enabled`, `crates/node/src/nested_setting.rs`). On: the node accepts the type for new indexes; such an index is Rust-node-only (the Java shell reads this format only as its `compact_wildcard` type), an operator deployment rule recorded in ADR form like ADR 0053 section 5; no automatic Java-refusal exists and none is claimed.
2. **Mapping**: type `wildcard`; params `null_value`, `ignore_above` (updateable, as stock; counted in UTF-16 units, reusing `document/values.rs::keyword`), `doc_values` (`alwaysSerialize`: GET mapping emits `"doc_values": true`), `normalizer` (only `default`), `meta`; deprecated params accepted as for other types via `DEPRECATED_PARAMS`; `fields` (multi-field under text/keyword, the common log shape) and `copy_to` as target are supported. `doc_values:false` is refused (the trigram index lives in the doc-values pair): deviation. The dynamic mapper never yields it. The reader's own `FieldType` (`mapping_types.rs`) learns it and `normalizer: "default"` no longer makes it unsearchable.
3. **Writer**: one value per document becomes a BINARY doc value in `rust_substring(shift)`; `Spec::field_info` sets the `accelerated.substring` attribute; a new default-no-op method on the `FieldNumbers` trait registers the format (as `vector_format`); the unpublished-writes overlay writer goes through the same trait. A second value after `null_value`/`ignore_above` is refused by `binary_doc_value`'s existing "appears more than once" error (deviation: stock keeps a sorted set). A value over 32,766 bytes is refused like a keyword's immense term. `index.serverless.wildcard.block_shift` (registry entry, index scope, immutable after create, 0..=`MAX_BLOCK_SHIFT`, default lucene-rust's `DEFAULT_BLOCK_SHIFT` = 5) reaches `Spec` through the mapping's resolved settings.
4. **Writer restore (blocking)**: the shard writer's open (`crates/writer/src/index/knn.rs`, `IndexWriter::open`) calls the engine's `restore_substring_formats` over `segment_fields` (a re-export in `oss-doc` or a dependency on `lucene-engine`), so a takeover or restart followed by a merge before any new document keeps the format.
5. **Lowering** (`oss-reader`, all on the field's own `Clause`s as `ExtendedQuery::Substring`, constant score): `term` = exact; `terms` = disjunction of exacts bounded by `max_terms_count` and the clause cap; `wildcard` = wildcard; **`prefix` = wildcard of `value + "*"` unescaped, as stock** (`WildcardFieldMapper.java:398`); `regexp` = regexp, `flags` other than `ALL` refused with a 400 (deviation: stock honours flags), `max_regex_length` applies, a malformed pattern maps to stock's error text; case-insensitive forms use `ci=true` (replacing the automaton paths in `case_insensitive.rs`, which need postings); `match` = term (no analyzer); a pattern that is all `*`, and `.*`, lowers to `exists`; `exists` uses doc values. `fuzzy` keeps its refusal; `range` is a 400 `illegal_argument_exception` (stock: `UnsupportedOperationException`, a 500).
6. **Refused clearly (400, field and type named), listed in `compatibility.md`**: sort, aggregations, `docvalue_fields`, collapse, highlight, `fields` retrieval unless it works through `_source` (decided in the PR), `field_caps` reports `aggregatable: false` (stock: true). `multi_match`/`query_string` with default field `*` include the field as stock does.
7. Not changed: `keyword`/`text`, existing indexes, the pruning digest (the type is not in `digest.rs` `NAMED_AS_MAPPED`, so it is never reported absent; a test pins this).

## Acceptance criteria

- AC-1: with the setting off a `wildcard` mapping is refused as before (same error, index stays Java-routed); with it on the stock parameters are accepted, GET mapping emits `doc_values:true` and omits a default `normalizer`, `ignore_above` is updatable and `null_value`/`doc_values`/`normalizer` are not, `doc_values:false` and a non-default normalizer are refused, a multi-field and `copy_to` into the type index and search.
- AC-2: oracle = recorded stock 3.10.0 answers (`fixtures/compat`, ADR 0017) for term, terms, prefix, wildcard, regexp and their `case_insensitive` forms on a 10,000-line corpus with leading `*`, `?`, escapes, patterns under 3 characters, non-ASCII and NUL bytes, plus a brute-force matcher on the node side; the engine's intended supersets (`İ`, Kelvin sign, empty value found by `*`) are listed in compatibility.md and tested as such; identical results after force-merge with differing block shifts across segments, deletes and updates, and for unpublished (overlay) documents.
- AC-3: durability: after a shard takeover/restart, a merge that runs before any new document keeps `Substring90` and the `accelerated.substring` attribute (test through the node's own writer open, red against the unchanged open).
- AC-4: stock quirks pinned by fixtures: unescaped `prefix`, `terms: [""]` matches nothing, `*` is `exists`, (a second value is accepted by stock and refused here: a recorded deviation), `ignore_above`/`null_value` order, `range` and `fuzzy` refusals; every refusal in B.6 returns a 400 naming field and type and none panics.
- AC-5: lucene-rust L1: on a counting directory a cold leading-wildcard search of 100,000 lines (single segment) makes at most 3 dependent read batches and no more bytes than the candidate blocks plus the gram postings; a no-gram pattern reads the field in bounded windows; with no `userfaultfd` the whole-file read is stated as the fallback in VERIFIED.
- AC-6: node request budget rows (`search.wildcard.cold.requests`, `.round_trips`, `.warm.requests`) enforced by `check-budgets`: round trips count the open as `search.cold` does and must be within the existing 3 (descriptor, commit, opening files) plus the announced batches as measured; warm repeat 0 requests; measured on the emulator and on RustFS (provisional).
- AC-7: memory: decompressing one block reserves from the node's query-execution pool before allocating, the cap above bounds it, and a test with values at the cap and a full block is refused cleanly when the pool is short; flush and merge of a `wildcard` field reserve for the gram map, and a measured peak is recorded in VERIFIED.
- AC-8: size and cost: for 100,000 generated lines (seeded) the field's doc-values pair is no larger than a `keyword` field's terms plus doc values over the same data; write throughput and CPU per document are measured and recorded (no percentage promised; the lucene-rust bench shows a slower index than plain BINARY, 22.7 s vs 8.9 s).
- AC-9: `index.serverless.wildcard.block_shift` (the registry's index prefix; stock has no such key) registered, immutability and validation per `docs/how-to/add-a-setting.md`; `serverless.wildcard.enabled` registered, dynamic, default false; no env knob.

## Test plan

Written first and seen red against the current refusal. AC-2/4 node tests over the real writer with the brute-force check inside each test so a lost hit fails; AC-3 via the writer open; AC-5 in lucene-rust; AC-6 in the budgets suite.

## S3 request budget

Writes: unchanged (the pair is part of the segment's one blob; no extra PUT, LIST or HEAD). Reads: the announced batches of AC-5, measured in AC-6; idle 0. CPU: write-time gram building (AC-8), query-time block decompression.

## Memory

AC-7. The gram map at flush/merge and the decoded block at query are the two new allocations; both are bounded and reserved.

## Switch

`serverless.wildcard.enabled`, default false, because the downside is measured (Rust-only format, slower index, refused sort/aggs). It flips when AC-6/7/8 are recorded and the owner agrees; per-index opt-in is the mapping itself.

## Risks

Stock behaviours not captured by fixtures; a trigram bug that loses hits (AC-2 brute force); an index created with the setting on and later turned off becomes unreadable by a new node: the setting gates creation and mapping update only, and an open index keeps being served.

Default decision, 2026-12-10 (six independent reviews in three rounds, all briefed with the facts and not a conclusion, all said stay off). Closed since the first round: arrays (ADR 0203), `docvalue_fields`, empty patterns, GET mapping, the fuzzy error; the multi-field write cost is 0.91x to 1.06x of keyword (provisional); stock's own terms aggregation on the field is wrong, so refusing it is accepted. What still blocks default-on by the build rule (no downside): (1) no enforced guard keeps a Java node off an index with the field (a Java node fails the shard open on the unknown `Substring90` name, reasoned from Lucene's format lookup and not run on a Java node; the guard belongs in the Java repo); (2) `normalizer`, `doc_values:false` and regexp `flags` (every type) are loud 400s where stock serves the request, and the owner has not accepted them in docs/compatibility.md; (3) the cost figures are sandbox measurements. Flip when (1) is built and run, or the Rust-only rule is signed off in an ADR, and (2) is closed or accepted; until then the Java-routed path serves these indexes in full.
