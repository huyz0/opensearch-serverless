# Existing route and a separate vector milestone

## Lexical route

`writer/mod.rs` and `writer/pipelined.rs` notify `TailSink::acked` after the
node WAL lands. `tail_node::Sink` passes all those records to `TailPush`; the
notification does not depend on a document request's refresh parameter.
`TailKeep` retains the bounded unpublished tail, and signed tail fetch/push
actions deliver it to a reader. `OverlayBuilder` builds an in-memory lexical
segment and masks older copies by id. A search's fresh-view selection and
admission run before query scratch is reserved.

`GET /{index}/_doc/{id}` takes the writer route. Its realtime version-map
lookup can refresh the local engine before fetching source; that is not a
published reader commit. `_search` takes the reader route and uses the
selected commit plus any ready tail view. These are distinct readers.

Explicit refresh first refreshes the writer engine. In serving/everywhere
visibility, a complete searchable lexical tail can satisfy the existing
visibility wait without publishing segments. This is why a seed write using
`refresh=true` alone is not evidence of a committed segment. Vector mappings
retain their separate required-publication path.

The existing native route is bounded by the writer's 20,000 records/16 MiB per
shard and 256 MiB per node, the reader's 100,000-record cap, 10,000 distinct
overlay ids, 64 queued builds, and its existing open-index pool reservations.
A build can be refused; this document does not promote eventual visibility in
the small passing fixture into a universal latency or read-your-writes promise.
Normal searches must not force a commit or fan out S3 writes to make progress.

The first publication is special: `LazyPublish::due_stretched` returns due
before checking the index age when this writer has never published the shard.
The existing publisher timer runs every 250 ms. Its initial pack-ledger and
manifest reads can therefore overlap a cold new-index search even with
`refresh_interval=-1`. The steady request-budget fixture explicitly publishes
a baseline in owner mode, restores everywhere mode through REST, warms the
committed view, and only then measures a new unrefreshed WAL tail. This isolates
the overlay operation without changing production defaults or publisher policy.

## Vector milestone, not implemented here

Main already carries exact-only vectors. `Overlay::build` selects
`Indexer::with_exact_knn` when `index.knn=false`. That code should be assessed
with the exact-only owner; it is not evidence that unpublished ANN vectors
work. The ANN overlay still calls `Indexer::block_routed`, whose vector-bearing
path refuses a caller that does not hand vectors to the engine.

Before extending that path:

1. Agree on a small explicit capability, initially one root float vector field
   with an already supported mapping. Refuse nested/model/native IVF/Disk HNSW
   tails until each representation is qualified. Preserve current mapping
   admission and normal vector refresh publication.
2. Reserve before parsing/building: retain the WAL source bound, cap the
   product of live tail ids and dimension, charge vector copies, index-builder
   scratch, graph or exact-search scratch, id masks and the finished view.
   Existing lexical source-size estimates alone do not prove those peaks.
3. Prove the engine can combine committed vector leaves and an in-memory tail
   without resurrecting replaced/deleted candidates. Ranking and filtering must
   use the masked live view, not merge two unbounded candidate lists. Existing
   HNSW effort settings and exact-only scoring remain owned by their lanes.
4. Carry the request-local refresh claim across opens, grants and owner
   changes. A lost/incomplete tail must not erase that floor. Capacity or
   unsupported capability is an explicit bounded refusal; search must not
   publish segments as recovery.
5. Qualify REST insert/replacement/partial update/delete, cold and warm readers,
   explicit refresh, authorization, crash/WAL replay and takeover. Assert every
   S3 operation and bytes for each phase; verify no segment PUT or LIST is
   introduced by search. Measure memory at the cap and one past it, and retain
   the existing distributed fault and normal review gates.

Blocking evidence still needed: a supported vector-preserving overlay engine
path, independently measured vector build/search peak bounds, a booted cold
restart contract, and coordination with exact-only and ANN owners. This slice
makes no vector visibility, recall, production S3, or latency claim.
