# Pruning digest: keyword bounds and absent fields

## Serves

[search-shard-pruning](../search-shard-pruning/SPEC.md) (ADR 0109). That digest rules a cold shard out only for a range on a one-dimensional numeric or date point field. A time-range alias search is covered; the same search filtered by a keyword (`term` on `region`, `status`, a tenant id), or by `exists` on a field only some schemas have, is not, so every such shard still costs its cold open (up to 3 GETs, one descriptor shared per index). This adds two facts to the commit manifest that a judged query can use. WarpSearch-style min/max skipping, brought to the shard level where it saves requests.

## Change

1. **Manifest key `field_bounds`** (new top-level key beside `digest`; the Java skips unknown top-level keys, `CommitManifest.parse` `default -> skipChildren`, so Java readers and writers are untouched, and a Java republish simply drops it).
   - `keywords`: per `keyword` mapped field that is indexed, `{"min": s, "max": s}`: the smallest and largest term of any segment's terms dictionary for it (`FieldTerms::min_term`/`max_term`, already parsed at open: no extra read). Only a bound that is valid UTF-8 and at most `MAX_BOUND_BYTES` (32) long is written; a field with a longer or non-UTF-8 bound is left out (a "maybe"). A field missing from some segments is covered by the union over the segments that hold it.
   - `absent`: the mapped, indexed leaf fields (any type) that no segment of the commit holds in any structure (no terms, points, doc values, norms or vectors in any segment's field infos). At most `MAX_ABSENT` (64) names, sorted.
   - A whole `field_bounds` object is capped at `MAX_FIELD_BOUNDS_BYTES` (2 KiB); fields past it are left out, never truncated.
2. **Judge** (`oss-reader::prune_judge`), on the lowered query, only on `MUST`/`FILTER` paths as today. Lowered shapes (checked against the code): keyword `term` is `ConstantScore(Term)` (already carried); `terms` is a bare `Clause::TermInSet`; `prefix` a bare `Clause::Prefix`; a keyword range is `Extended(MultiTerm(TermRange))` and is unwrapped; `exists` is `ConstantScore(Exists)` for a field with doc values or a text field, and `ConstantScore(Term("_field_names", name))` for an indexed-only keyword. New arms:
   - `Term`, `TermInSet` (every term), `Prefix`, and the `TermRange` inside `MultiTerm`, on a field with `keywords` bounds: excluded when every term it can match is below `min` or above `max` (byte order). A prefix `p` excludes only when `p > max` bytewise and `max` does not start with `p`, or when `min > p` and `min` does not start with `p`; a prefix of `min` never excludes.
   - `Exists` of an `absent` field, `Term("_field_names", n)` with `n` absent, any term query above on an absent field, and a `PointRange` on an absent field: excluded.
   - Everything else (wildcard, regexp, fuzzy, case-insensitive automata, normalizer fields, which lower to Unsupported or a multi-term automaton) is a "maybe".
   - `search_prune::judgeable` must let a search whose query has these clauses reach the judge.
3. **Writer** computes both with the numeric digest (`oss-writer::index::shard::digest`), from segment metadata the reader already holds (terms metadata is read when the segment opens; verify no lazy `.tmd` read). Written always, as the numeric digest is: no switch (the cost is a bounded few hundred bytes of a register already read, measured in VERIFIED); it takes effect at each shard's next publish, and older manifests simply have none. `absent` means: a mapped indexed leaf with no FieldInfo in any segment having any of index options, doc values, point dimensions, norms or vector dimensions (a field whose documents were all deleted counts as present: conservative).

## Acceptance criteria

- AC-1: the manifest encodes and parses `field_bounds` (round trip); a manifest without it, with unknown keys inside it, or with a field whose min exceeds its max parses without bounds for that field; a Java-recorded manifest (no `field_bounds`) is unchanged byte for byte by decode then encode.
- AC-2: a Rust writer's published manifest carries, for a keyword field, the smallest and largest term over all segments (computed from each segment's terms metadata, which keeps a deleted document's terms until a merge drops them, so the bounds only ever widen); a field with a bound over 32 bytes, or non-UTF-8, has no entry; a mapped indexed field no segment holds is in `absent`, one any segment holds in any structure is not.
- AC-3: judging, each through the real lowering: a term outside `[min, max]` excludes, one equal to a bound does not; `terms` with all values outside excludes, with one inside does not; a prefix wholly above max or below min excludes, a prefix of `min` or of `max` does not; a keyword range wholly outside excludes, touching a bound does not; `exists` (both lowered forms) and a term query on an `absent` field exclude; `should` and `must_not` never exclude; `case_insensitive`, `wildcard`, `regexp`, a normalizer field, an unbounded field and a lowering error are a "maybe"; an empty commit (every field absent) excludes only the queries above; a nested leaf is judged by its dotted name.
- AC-4: with `serverless.search.prune.enabled` on, a search of an alias over N single-shard indexes whose keyword `term` filter matches one opens one shard and reports `skipped` N-1; the same for `exists` on a field only one index holds; hits and aggregations equal the switch-off answer.
- AC-5: the manifest of a commit after a publish written before this change parses and is judged exactly as before; after the next publish it carries the new keys.
- AC-6: measured: the pruned cold search over 3 shards makes no more requests than the numeric prune row in `docs/request-budgets.md` (a pruned shard still costs its head read); the manifest of an index of 20 keyword fields with 12-byte names and values grows by the exact bytes stated in VERIFIED and never past 2 KiB.

## S3 request budget

GET, PUT, LIST, HEAD: no new request of any kind. The register carries up to 2 KiB more (2 KiB at most, measured in VERIFIED; how often the register is read per index was not measured), read where it was already read. Saved: each pruned cold shard avoids its commit's opening reads, its commit and opening reads (a pruned shard still pays one head GET, the descriptor stays shared). Idle: 0. CPU: at publish, one pass over segments x fields of already-parsed metadata; at judge, one byte comparison per bounded clause and a sorted-list lookup per absent check.

## Memory

At most 2 KiB more per cached digest in the existing prune cache (already bounded by 8 MiB).

## Switch

None: written always like the numeric digest (no downside beyond bounded register bytes, measured); judging stays behind `serverless.search.prune.enabled`.

## Risks

A bound that is too narrow wrongly prunes a shard: bounds are the union over all segments of a commit, deleted documents included, exactly as the numeric digest; the same verified-digest and quiet-head rules apply. Text fields are not bounded (their terms are analysed and the bounds would hold little). Geo bounds are not in this change: a later slice if the two-dimensional BKD root bounds prove as cheap.
