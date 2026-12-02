# A search skips the cold shards it provably cannot match, and caps the cold shards it opens

## Serves

Wide searches (an alias over many daily indexes with a time-range filter, a many-shard index with a
numeric filter) open every shard they name. On a node that has not served those shards, each is a cold
open: the descriptor, the commit register, then the segments' opening reads, plus whatever the query
reads, and an `open_indexes` charge that can evict shards other searches are using. The Java shell
skips such shards with a per-commit pruning digest (`store/PruningDigest.java`, used by
`ops/SearchFanout.prune`) and refuses a search that would activate more than
`serverless.search.max_activations_per_query` cold shards (`SearchFanout.run`, default 1,024). The
Rust node has neither. This ports both and improves on the Java's design where the Rust node allows. Decision:
[ADR 0109](../../adr/0109-a-search-skips-cold-shards-its-digest-rules-out.md).

## Change

### 1. The digest in the commit manifest (`oss-format`, `oss-writer`, `oss-node` writer)

- `oss_format::manifest` reads and writes `digest`, the Java's JSON shape: per field `type`, `min`,
  `max`, and for a date `format` and `locale`. Unknown keys are skipped; a field missing `type`,
  `min` or `max` is dropped, as the Java drops it. Types kept: `long`, `integer`, `short`, `byte`,
  `double`, `float`, `date`, `date_nanos`; anything else is dropped on read (a "maybe").
- The Rust writer computes the digest of exactly the commit it publishes, from the committed
  segments' BKD root bounds (the `.kdm` metadata the shard's reader already parses at refresh), over
  the 1-dimension point fields the mapping types as one of the types above. A field missing in any
  segment is still covered by the union over the segments that hold it (a segment with no points for
  a field holds no value for it). Dates carry the mapping's format and the locale tag `und`
  (`Locale.ROOT`), what the Java writes for the same mapping.
- Written always, no switch: it adds no request, a few hundred bytes to a register already read,
  and microseconds at publish (measured, VERIFIED.md). Java coordinators prune on a digest they
  read, so the Rust digest is written in exactly the Java's form (`format` from the mapping,
  `locale` `und`, as the Java's recorded manifests show).
- Publishes that adopt a predecessor's log, and restores, carry no digest: such a commit is not
  pruned until the shard's next ordinary publish.
- Restored and stock-imported manifests carry no digest, as now: a shard with no digest is never
  pruned.

### 2. The prune phase (`oss-reader`, `oss-node`)

Before a search over two or more shards fans out:

1. **Plan from the descriptor, not by opening shard 0.** Today `shard_plan` opens shard 0 of every
   index just to learn its shard count, which defeats pruning for single-shard daily indexes (the
   common time-series layout). The plan reads only the descriptor of an index with no shard open
   here (one GET, shared by all its shards), or uses an open shard's metadata.
2. **Only cold shards are judged.** A shard open here is never judged: the Java reads its head and
   manifest anyway; for a warm shard the point query already stops at the BKD root, so judging it
   saves no request and almost no CPU.
3. **Manifest first, head only when the digest excludes.** For each cold shard of a non-bucket
   index, read the commit register, or look at (not take) the commit this node was pushed, which
   costs nothing. The query is judged against its digest; only a shard the digest excludes then has
   its head read, uncached, and is pruned only if the head names no owner and no writers, carries
   the index's uuid, and is at the manifest's term. A writer that took the shard after the register
   was read has raised the term or holds it, so the order is safe without a cache. An owned shard
   can hold refreshed writes its published digest does not cover, and staged commits exist only
   while a writer holds the head (hibernation publishes without staging before it gives a head
   back). The Java reads head and manifest for every shard.
4. **The read is reused.** A cold shard that is not pruned opens from the descriptor and register
   bytes the phase read (the pushed-commit and staged-commit rules of `find_commit` still apply), so
   a search that prunes nothing costs no more requests than today, and fewer: one descriptor per
   index instead of one per shard.
5. **Judged by the shard's own query lowering.** The Java judges the DSL with a second parser of
   ranges, dates and numbers beside the real one. Here the query is lowered once per index with the
   same `to_lucene` the shard runs (the index's mapping, the request's single `now`), and the lowered
   tree is judged: a `PointRangeQuery` of one dimension on a digested field is disjoint when its
   packed upper is below the digest's packed minimum or its packed lower above the maximum, exactly
   the BKD root test; `MUST` and `FILTER` clauses and `ConstantScore`/`Boost` carry a "no" upward;
   `match_none` is a "no"; everything else, and any lowering error, is a "maybe". Exclusive bounds,
   date math, time zones, rounding and numeric coercion are therefore the query's own, not
   re-derived. The digest's numbers are encoded to packed bytes by the mapping's type; a type or
   width that disagrees with the mapping is a "maybe".
6. **Not judged**: a search with `suggest`, a `global` aggregation or a `terms` aggregation with
   `min_doc_count: 0` anywhere in the tree (stock's `mustVisitAllDocs`), an index that pins
   analyzers, a `knn` or `rescore` section, a
   point in time, a frozen view, or one shard. A search whose query has no range, term or
   `match_none` reachable through `must`/`filter` skips the phase before any read.
7. If every shard is pruned, one is still searched so aggregations keep their shape: an open one
   if any, else the first.
8. Pruned shards are reported as stock reports skipped shards: in `_shards.total`, `successful` and
   `skipped`.

Not ported: the Java's `DigestRollups`, prefix-group registers that resolve a wildcard pattern and
rule out whole indexes. The Rust node refuses wildcard patterns (aliases instead) and caps a search at
64 indexes and 1,024 shards, so rollups would add 64 register reads to save at most that many.

Kept between searches (`serverless.search.prune.keep_millis`, dynamic, 0 to 60,000, default 2,000,
the same keep as a released head's freshness verdict):

- Each pruning index's descriptor bytes and meta. A kept descriptor stands in for a read only while
  younger than the keep; one read again whose bytes differ drops every shard kept for the index, so a
  mapping change, a restore under the same name (a new uuid) or a shard count change is never judged
  on what was kept.
- Each skipped shard's commit term and digest, with when its head was last read quiet. The digest is
  *verified* once a register read that started after a quiet head read finished is still at that
  term (a sight another search took during the read proves nothing of it): a quiet head
  takes no later publish at its term, so that register holds every write of it. A verified digest
  that rules the query out skips its shard with no request while its quiet head is younger than the
  keep, and with one head read after it; a sight refreshes only an entry at its own term and uuid,
  and the keep counts from when the head read started. An unverified one reads the register again. A head that is
  not quiet, or a register whose digest no longer rules the query out, forgets the shard.
- A kept descriptor judges, never opens: when a shard of its index is not skipped and not open
  here, the descriptor is read again before the open; other bytes replace it and drop the registers
  read under it.
- Bounded: 4,096 indexes or shards, 8 MiB of descriptor and register bytes; at either bound all is
  dropped. With a keep of 0 nothing stands in for a descriptor or head read, but a verified digest
  still saves the register.

Switch: `serverless.search.prune.enabled`, a dynamic cluster setting, default **off**. The plan from
the descriptor (step 1) and the reuse of its read (step 4) win everywhere and are not behind it.

### 3. The cold-shard cap (`oss-node`)

- After pruning, the shards not open on this node are counted. More than
  `serverless.search.max_cold_shards_per_query` (dynamic cluster setting, default 1,024, the Java's
  default and the node's existing shard cap per search, so nothing is refused by default) refuses the
  search with 400 before any shard is opened, with the Java's message, unless the request passes
  `allow_partial_activation=true`: then the open shards and the first cold ones within the cap are
  searched, the rest reported as failed shards (`not searched: the query's activation budget of N
  was spent on other shards`).
- Pruned shards do not count, so the cap bounds what a query actually opens.

## Acceptance criteria

- AC-1: a manifest with the Java's digest parses to the same fields and bounds; one without parses
  with no digest; unknown keys and types are skipped; encoding then parsing gives the same digest,
  and the Java's own recorded manifest with a digest round-trips.
- AC-2: a Rust writer's published manifest carries the digest of its commit: per digested field
  the smallest and largest value of the documents, dates in epoch milliseconds with the mapping's
  format; a field of a type not digested has no entry; after a merge and after deletes the digest
  still covers every live value.
- AC-3: judging: a range strictly outside a field's bounds excludes; one touching a bound by an
  inclusive end does not; an exclusive end equal to the bound excludes only when the lowered query
  says so; `must`/`filter` carry exclusion, `should`/`must_not` never do; an unmapped or undigested
  field, a type mismatch, a lowering error, date math with `now`, and a time zone each follow the
  shard's own lowering.
- AC-4: with the switch on, a search over an alias of N single-shard indexes with a time range
  matching one opens one shard and reports `skipped` N-1, with the same hits as with the switch off.
- AC-5: a shard whose head names an owner, names writers, carries another uuid, or is at a term other
  than the manifest's is not pruned even when its digest excludes the query; a write taken and
  refreshed just before the search is found.
- AC-6: a shard open on the node is not judged and makes no request for pruning.
- AC-7: a search whose digests exclude nothing costs no more requests than with the switch off (an
  excluded but owned shard costs one head GET more, its own budget row); a cold
  multi-shard index costs one descriptor GET, not one per shard.
- AC-8: when every shard is pruned, one is searched and the response has its aggregations' shape.
- AC-9: with the switch off, nothing is judged and no register or head is read for it; `ignore_unavailable`
  opens no shard 0.
- AC-10: the cap refuses a search with more cold shards than the setting, with 400 and no shard
  opened; `allow_partial_activation=true` answers from the shards within it and lists the rest as
  failed; pruned and warm shards do not count.
- AC-11: request budgets: rows `search.prune.*` in [request-budgets](../../request-budgets.md) for a
  pruned cold shard, an unpruned cold shard, and an excluded owned shard.
- AC-12: measured on the emulator with latency (provisional): requests, bytes, p50/p99 of a 30-index
  alias with a one-day range, switch on against off; CPU of the digest at publish and of judging.
- AC-14: a repeat search within the keep skips the same shards with no request once the registers
  have been read again after the quiet heads; with a keep of 0 a verified shard costs its head and
  the descriptor, not its register.
- AC-15: a commit published at the term a head was seen quiet, before that head read, is judged on
  the new register, never on the kept digest; a verified shard whose head was taken since is
  searched.
- AC-16: a descriptor whose bytes change drops what was kept for its shards; a shard opened within
  the keep opens on a descriptor read in that search, not the kept one; a quiet sight taken after a
  register read started does not verify it.
- AC-13: a search with `suggest`, a `global` aggregation, a `terms` with `min_doc_count: 0`, or over an
  index that pins analyzers is not judged.

## S3 request budget

Per cold shard, against today (descriptor, register, opening reads `o`, query reads `q`):

| Case | Today | With pruning |
|---|---|---|
| pruned | 2 + o + q | descriptor (one per index) + register + head, no open |
| not excluded | 2 + o + q | register + o + q, and one descriptor per index instead of per shard |
| excluded but owned | 2 + o + q | register + head + o + q (one more GET and round trip) |
| warm | q | q (not judged) |
| pruned again, verified, head quiet within the keep | 2 + o + q | 0 |
| pruned again, verified, head stale | 2 + o + q | head, and the descriptor when older than the keep |

No LIST, nothing idle, nothing that scales with documents or time.

## Risks

- A digest narrower than its commit would lose hits silently. Mitigations: computed from the
  committed segments themselves, union over segments, owned shards never pruned, every
  unrecognised case a "maybe".
- With the defaults (`OSS_HIBERNATE_AFTER_MS` and `OSS_GIVE_BACK_AFTER_MS` 0) a writer never gives a
  head back, so most shards stay owned: an excluded shard then costs one more head GET and prunes
  nothing. This is why the switch is off. Asking the holder over transport whether it holds writes
  past the published commit (no S3 request) would let owned, quiet shards be pruned; a follow-up.

## Decision record

Two independent reviews (2026-12-02) agreed on: the digest written always, no switch; the rollups
not ported; pruning off by default (owned shards under the default config, see Risks); the cap's
default 1,024; only cold shards judged. Holes they found and this design closes: the head read
uncached with uuid, writers and term checks (a cached "unowned" verdict could prune a shard just
taken and written); `terms` with `min_doc_count: 0`; pinned analyzers; a pushed commit looked at, not
taken; `-0.0` against `+0.0` in a floating union; an integer bound past 2^53 for a floating type
dropped rather than rounded; `ignore_unavailable` planning without opening shard 0.

The head condition, reviewed again while building the prune phase (2026-12-02): a give-back
(`ShardHeadStore::release`) keeps the head's `writers`, so the question was whether "no writers"
could be dropped. Two reviews disagreed; a third broke the tie, 2 to 1, for keeping it: `writers`
is shortened only by a takeover's `settle`, for the logs it read and published, and a predecessor
with no lease is left named because its log was never read, so a released head can show no owner
at the commit's term while that node's log holds acknowledged records. A shard written, published
and handed back has no writers and is pruned. The reviews also found:

- A race in the writer's capacity eviction: the shard was recorded asleep and its slot dropped
  before its head was given back, so a write in that gap woke it at the same term, was
  acknowledged, and then lost its head to the release (unpublished, named by no writer; a data-loss
  bug on its own). Fixed in the same change: the head goes back while the shard's groups are held,
  as a hand-back does. `an_eviction_racing_a_write_never_leaves_a_held_shard_with_an_unowned_head`
  failed 2 of 3 runs before the fix.
- Reading the register before the head leaves a window: an owner that publishes a second commit at
  the same term and releases between the two reads is judged on the first. A cold open on that
  register has the same window (it asks the first commit's writer, which no longer holds anything),
  so pruning is no worse than searching; reading the head first would close both at one head GET
  for every cold shard judged, against the rule that a search pruning nothing costs no more.

The verdict cache (2026-12-02): two independent reviews of four options (no cache; cache the
verdict for a TTL; cache the digest and term and read only the head; cache the digest and read
neither inside a keep) both chose the third with a keep, which this builds: cache the verified
term and digest, keep a quiet head's sight for 2 s, and never let a kept uuid or mapping stand in
for the descriptor past the keep. Their reasons: the head GET is the proof a skip needs, and a
cached verdict without it could skip a shard just taken and written; 2 s matches the existing
released-head verdict in the freshness check, so a skip is no staler than a search of an open
shard; the register is the only read whose answer cannot change while its head is quiet at the
same term, so it is the one to stop reading, but only after a register read that follows a quiet
head (this also closes the register-then-head window above for kept shards). The implementation's own two reviews (both BLOCK on the first cut) found three holes, now
closed: overlapping searches let a quiet sight taken after a register read verify it, so a stale
digest skipped with no time limit (now: a sight must finish before the read starts); a quiet sight
refreshed an entry another search had replaced at a later term (now: term and uuid must match);
a kept descriptor fed the opens of shards not skipped (now: read again before an open). They also
asked that the ADR record the accepted keep (amended), that the keep count from the head read's
start, and that an entry past the byte bound be refused. A second round: one MERGE, one BLOCK
(a verified entry stored its sight's start as its finish, so a third overlapping search could
verify on it), fixed by keeping both times; also taken from it: a shard evicted before its open
never reads a kept descriptor, and a descriptor found changed before an open unskips its index's
shards. Hazards named
and the tests that hold them: a commit published at the seen term (AC-15), a restore or mapping
change under the same name (AC-16), a head taken since (AC-15), the bound (unit tests in
crates/node/src/search_prune_kept.rs).
