# Qualify lexical visibility before refresh

The WAL tail and lexical overlay already ship, enabled by default. This slice
qualifies their public REST behavior without introducing another visibility
mode, changing defaults, parsing queries differently, or adding storage calls.
Stock OpenSearch's refresh contract is the separate baseline: realtime GET can
read an acknowledged write before search sees it; explicit refresh establishes
search visibility. Early visibility is not a stock read-your-writes guarantee.

The native path is the existing `OSS_TAIL_OVERLAY=true` node configuration
and `index.serverless.search.tail_overlay.enabled=true` index setting. Both are
already on by default under [ADR 0035](../../adr/0035-the-tail-overlay-is-on-by-default.md).
This work does not change that decision. An explicit overlay-off deployment
provides the comparison; it is not described as the current default.

## Acceptance criteria

- AC-1: with the existing tail overlay explicitly enabled and automatic refresh
  disabled, REST lexical search eventually sees acknowledged inserts,
  replacements and deletes before explicit refresh. It returns the latest
  source once per id, masks replaced earlier terms, and preserves the same
  live results after explicit refresh. The test has a finite wait bound.
- AC-2: with the node overlay disabled, an inserted document is absent from
  search before refresh and present afterwards; realtime GET finds it before
  explicit refresh. The default setting is documented separately from this
  stock-like configuration.
- AC-3: the same pre-refresh search route enforces authentication and index
  authorization; an authenticated user permitted on another index cannot read
  the tail's source. No new authentication or authorization path is introduced.
- AC-4: a crash and restart retain acknowledged lexical writes through WAL
  recovery. Evidence distinguishes a cold search before owner recovery from
  realtime GET and explicit refresh after recovery; no stronger restart
  visibility guarantee is inferred.
- AC-5: above an explicitly published and warmed baseline, a metered REST bulk
  insert/replacement/delete adds exactly one WAL PUT. All searches needed to
  observe the tail, mask old ids and read latest source add zero of every S3
  operation kind and zero bytes; no new segment is published. Initial publication
  and transport authentication setup are outside this steady measurement and
  are identified separately. No existing budget is relaxed.

## Bounds and risks

Use the existing node/index tail switches, 64-job overlay queue, 10,000 distinct
overlay-id limit, charged build estimate and existing shard/node tail limits.
An overflow or build refusal does not justify a forced commit, S3 fanout or an
unbounded retry. This qualification uses scalar/text fields on one shard;
distributed failure, saturation and production latency remain outside its claim.

The vector milestone requires a separate design: a capability check before
admission, vector-preserving indexing of a bounded WAL tail, a complete
checkpoint-covered view, charged graph/build/search memory and explicit
unsupported-operation refusals. It must reuse the existing auth and refresh
claim floors. Current vector refresh publication is retained. Do not retune ANN,
change exact-only mappings, or publish from an ordinary search to fill this gap.

## S3 request budget

No production change. The steady three-operation bulk uses one WAL PUT and
438 written bytes. Its tail visibility and follow-up searches add zero
operations and zero read/written bytes. Cold new-index opens are separate:
the existing first-publication timer runs even with `refresh_interval=-1`, so
its metadata reads can overlap a cold query. No deterministic cold-operation
budget or deployment-idle measurement is claimed. No new request or timer exists.

[Existing route and separate vector milestone](DESIGN.md).
