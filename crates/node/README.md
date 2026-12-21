# oss-node

The [core REST delivery plan](../../docs/core-rest-plan.md) tracks remaining
compatibility gaps. Named field capability requests support
[constant index filters](../../docs/specs/field-caps-requests/SPEC.md)
without document searches.

The [core REST sweep](../../docs/core-rest-sweep.md) covers Grok discovery,
field and setting selectors on named indices, and routing checks for
document explanations and term vectors. Field mapping reads can also
[expand mapper defaults](../../docs/specs/field-mapping-defaults/SPEC.md)
from the same descriptor.

Use [live branches](../../docs/how-to/live-branches.md) to fork a catalog-backed
deployment or one index while writers run. New live sources place journal
partitions over the current ingest leases and hand busy shards back after a join.
[Offline branches](../../docs/how-to/branch.md)
support sealed prefixes.

The node binary. Wires the roles together; each role is compiled in only when its Cargo feature (build switch) is on.

## Owns
Process start-up, configuration loading, role selection. No domain logic: `src/main.rs` is wiring only, and the library (`src/lib.rs`) holds what is tested.

Writer nodes read `serverless.janitor.checkpoints` at startup. This enables
the [standalone shard checkpoint guard](../../docs/adr/0214-disposable-shard-checkpoints.md)
for term sweeps. It defaults off and exposes no client API.

## Depends on
Every role crate, each optional behind its feature: `reader` (default), `writer`, `coordinator`; and `oss-types` for the settings registry.

## Entry points
`cargo run -p oss-node`, or `cargo run -p oss-node --features writer,coordinator`.

`settings::registry()` collects the settings of every crate the binary is built with and checks them ([docs/specs/settings-registry/SPEC.md](../../docs/specs/settings-registry/SPEC.md)).

With `reader`, `search::start_reader` serves `GET|POST /{index}/_search` over the indexes under a deployment base, through `search::SearchService`, which opens an index on its first search and keeps it open, charged to the `open_indexes` pool, closing the least recently searched when the pool is full (`open_indexes`, [reader-budgets](../../docs/specs/reader-budgets/SPEC.md)). Contract: [docs/specs/reader-search/SPEC.md](../../docs/specs/reader-search/SPEC.md). `search_count` adds `GET|POST /{index}/_count` as the exact total of a size-0 search ([docs/specs/count-api/SPEC.md](../../docs/specs/count-api/SPEC.md)). With `coordinator` it also serves `GET /_cat/count/{index}`, that count drawn as stock's cat table ([docs/specs/cat-count/SPEC.md](../../docs/specs/cat-count/SPEC.md)). `search_field_caps` adds `GET|POST /{index}/_field_caps?fields=` over named indices ([docs/specs/field-caps-api/SPEC.md](../../docs/specs/field-caps-api/SPEC.md)). `search_msearch` adds `GET|POST [/{index}]/_msearch`, running each search of the body as its line ends ([docs/specs/msearch-api/SPEC.md](../../docs/specs/msearch-api/SPEC.md)). `search_validate` adds `GET|POST [/{index}]/_validate/query`, building the query over shard 0's mapping without a search ([docs/specs/validate-query-api/SPEC.md](../../docs/specs/validate-query-api/SPEC.md)). `search_template` adds `GET|POST /_render/template` and `GET|POST [/{index}]/_search/template`, rendering an inline mustache template with `oss_reader::template` and searching the result ([docs/specs/search-template-api/SPEC.md](../../docs/specs/search-template-api/SPEC.md)). `search_rank_eval` adds `GET|POST /{index}/_rank_eval` over the precision, recall and reciprocal-rank metrics, running each rated request as a search ([docs/specs/rank-eval-api/SPEC.md](../../docs/specs/rank-eval-api/SPEC.md)). `search_analyze` adds `GET|POST [/{index}]/_analyze` over the `standard` and `keyword` analyzers ([docs/specs/analyze-api/SPEC.md](../../docs/specs/analyze-api/SPEC.md)).

Coordinator-local search resolves the fresh/overlay reader before estimating
query scratch, so admission uses the document count actually searched. Freshness
and overlay construction keep their own budgets. See `docs/specs/search-view-admission`.

With `writer`, `writer::WriterRole` holds the shards this node writes and applies a write to the engine, stages its record in the node's one log through the committer, and acknowledges only once the blob landed; a failed stage releases the shard. A node writing the quorum write log (`WriterRole::with_quorum_log`) stages the shards of `ebs` indices there instead, and refuses to open, take over or split an `ebs` shard it cannot serve ([ebs-quorum-writer](../../docs/specs/ebs-quorum-writer/SPEC.md)). `writer::RoleTarget` is its `bulk::Target`; a shard held elsewhere goes through `writer::Routes::forward`. Contract: [docs/specs/node-writer/SPEC.md](../../docs/specs/node-writer/SPEC.md).

With `writer`, `forward::BulkForwarder` sends a shard's bulk to its owner, signed, and is the one call site of `EarlyRevoke::on_refused` for a refused connect (`serverless.lease.early_revoke`, on by default). Contract: [docs/specs/forward/SPEC.md](../../docs/specs/forward/SPEC.md).

With `writer`, `bulk_handler::BulkHandler` is what an owner runs for a forwarded bulk: it applies the group to its shard with `WriterRole::apply_group` and answers each item's outcome. Contract: [docs/specs/node-bulk-handler/SPEC.md](../../docs/specs/node-bulk-handler/SPEC.md).

With `writer`, `cluster_owner::ClusterRoutes` is the cluster half of `writer::Routes`: the owner of a shard by rendezvous over the held leases, and a group forwarded as one bulk through `BulkSend`. Contract: [docs/specs/node-cluster-routing/SPEC.md](../../docs/specs/node-cluster-routing/SPEC.md).

With `writer`, `WriterRole::staged` remembers the manifest a shard's last publish produced and `newest::NewestHandler` answers a reader's `internal:serverless/commit/newest` ask with it, from memory. Contract: [docs/specs/writer-newest/SPEC.md](../../docs/specs/writer-newest/SPEC.md).

With `reader` and `writer`, `search_shard_action::SearchShardHandler` answers a Java coordinator's `internal:serverless/search/shard` for a shard this node writes, while `lease_age::LeaseAge` says the node renewed its lease recently. Contract: [docs/specs/java-search-shard-action/SPEC.md](../../docs/specs/java-search-shard-action/SPEC.md).

With `reader`, `newest_ask::TransportNewestAsk` is a `NewestSource` a cold open asks for the newer commit a staging writer holds (`SearchService::set_newest_source`; setting `serverless.reader.newest_commit_ask`, off by default; `newest_ask::install`). Contract: [docs/specs/reader-newest-ask/SPEC.md](../../docs/specs/reader-newest-ask/SPEC.md).

With `reader`, `tail_overlay::install` installs an `OverlaySource` a search asks for the overlay of the shard it serves (`SearchService::set_overlay_source`; setting `serverless.search.tail_overlay.enabled`, on by default). Contract: [docs/specs/reader-overlay-source/SPEC.md](../../docs/specs/reader-overlay-source/SPEC.md). `overlay_builder::OverlayBuilder` is the source over `TailHeld`: it builds on a worker thread, never in a search, and charges the `open_indexes` pool without evicting ([docs/specs/node-overlay-builder/SPEC.md](../../docs/specs/node-overlay-builder/SPEC.md)). `OverlayBuilder::fetching` also asks a shard's writer once per stage for the records past the commit ([docs/specs/node-overlay-fetch/SPEC.md](../../docs/specs/node-overlay-fetch/SPEC.md)). `tail_overlay::wire` turns all of it on for a node under the setting and hands back the push handler to register ([docs/specs/node-overlay-wiring/SPEC.md](../../docs/specs/node-overlay-wiring/SPEC.md)).

A reader-shard request retains finite refresh claims across its at-most-three commit reopens and existing owner redirection. The searched view must cover the learned claim through a published checkpoint or a complete tail with a covering finite refresh claim. Later unanswered checks, lower claims, grant changes, visibility changes or a writer-less manifest cannot erase this floor; a writer-less commit must cover it with its own checkpoint. This floor is request-local; an unreachable writer before any claim is learned retains the existing fallback.


With `writer`, `tail_keep::TailKeep` holds the writes a node acknowledged and has not published (20,000 records and 16 MiB a shard, 256 MiB a node) for a reader opening an older commit. Nothing calls it yet. Contract: [docs/specs/writer-tail-keep/SPEC.md](../../docs/specs/writer-tail-keep/SPEC.md).

`tail_serve::TailServe` answers a reader's tail fetch from it (records past the reader's commit, a subscription with a 600 ms grant, the claim); nothing registers it as a handler yet. Contract: [docs/specs/writer-tail-fetch/SPEC.md](../../docs/specs/writer-tail-fetch/SPEC.md).

`tail_push::TailPush` queues the writes a node acknowledged and, on `flush`, sends each subscribed reader one `PushRequest` and counts its answer through `TailServe`; the caller schedules the flush and nothing calls it yet. Contract: [docs/specs/writer-tail-push/SPEC.md](../../docs/specs/writer-tail-push/SPEC.md).

With `reader`, `tail_held::TailHeld` holds the writes a writer pushed a reader (100,000 records a shard) and the grant its fetch answered; nothing applies them yet. Contract: [docs/specs/reader-tail-held/SPEC.md](../../docs/specs/reader-tail-held/SPEC.md).

The tail's transport (docs/specs/node-tail-links/SPEC.md): with `writer`, `tail_link::TransportTailLink` sends a tail push to a reader a lease names and `TailFetchHandler` answers a fetch from `TailServe`; with `reader`, `tail_reader_link::TailPushHandler` gives a push to `TailHeld` and `TransportTailFetch` asks a live writer for the records past a commit. Nothing registers the handlers yet.

With `writer`, `cluster_route`, `health_route` and `cat_route` serve `GET`/`PUT /_cluster/settings`, `GET /_cluster/health[/{index}]`, `GET /_cat/health` and `GET /_cat/indices`, `/_list/indices` `GET /_cat/shards` (`cat_shards`, [docs/specs/cat-shards/SPEC.md](../../docs/specs/cat-shards/SPEC.md)) `GET /_cat/segments` (`cat_segments`, [docs/specs/cat-segments/SPEC.md](../../docs/specs/cat-segments/SPEC.md)) and `GET [/{index}]/_stats` (`index_stats`, [docs/specs/index-stats/SPEC.md](../../docs/specs/index-stats/SPEC.md)); with `coordinator` too, `cluster_state_route` serves `GET /_cluster/state[/{metric}[/{indices}]]` ([docs/specs/cluster-state/SPEC.md](../../docs/specs/cluster-state/SPEC.md)), registered by `Assembled::with_cluster_state` over the registers and the decisions in `oss-coordinator`; the assembly registers the settings and the index tables, and `Assembled::with_health` the health routes over a `HealthSource` (`StoreHealth` reads the membership and the shard heads). Contract: [docs/specs/node-cluster-routes/SPEC.md](../../docs/specs/node-cluster-routes/SPEC.md).

With `reader` and `writer`, `resolve_route` serves `GET /_resolve/index/{index}` over the descriptors: the indices, aliases and data streams a name, a list or a trailing-`*` pattern stands for ([docs/specs/resolve-index/SPEC.md](../../docs/specs/resolve-index/SPEC.md)).

`handlers::Registry` holds the transport actions a node serves, each behind the signature check, and refuses a second handler for an action; the assembly adds each role's handler to it ([docs/specs/node-handlers/SPEC.md](../../docs/specs/node-handlers/SPEC.md)).

`SearchService::open(index, shard)` opens any shard of an index, one open shard each in the `open_indexes` pool; the HTTP search still serves indexes of one shard ([docs/specs/node-multi-shard-open/SPEC.md](../../docs/specs/node-multi-shard-open/SPEC.md)).

`GET|POST /_analyze` and `/{index}/_analyze` support
[simple, whitespace, stop and classic](../../docs/specs/analyze-builtins/SPEC.md)
alongside standard, keyword and [English](../../docs/specs/native-english-analyze/SPEC.md).
The reader reserves native analyzer scratch before construction. Index-defined
analyzers and extension pins keep their existing dispatch.

With `reader` and `writer`, `Assembled::wire_tail` turns the tail overlay on under `serverless.search.tail_overlay.enabled` (on by default): `tail_node::wire` builds the keep, serve, push and flush timer, installs the overlay builder, sets the writer role's `TailSink` and returns the `handlers::Registry` holding the tail fetch and push actions. `tail_node::LeaseWriters` is the `LiveWriters` over the node's leases. Contract: [docs/specs/node-tail-wiring/SPEC.md](../../docs/specs/node-tail-wiring/SPEC.md).

With `reader` and `writer`, `boot::start` starts a node from `OSS_*` environment configuration (`boot::NodeConfig`): it opens the store, enrols and renews the node's lease, builds the write log over the shard heads, assembles the roles and the health routes, and listens; `main` calls it. `Node::crash` stops a node without releasing its lease, as a killed process would. It also serves the native transport and routes each write to the node that owns its shard. `OSS_ROLES` picks the roles its lease names (`ingest`, `search`, both by default, or `none`); a node without `ingest` opens no shard and hands writes to one that has it ([docs/specs/node-roles/SPEC.md](../../docs/specs/node-roles/SPEC.md), [docs/deployment.md](../../docs/deployment.md)). Contract: [docs/specs/node-boot/SPEC.md](../../docs/specs/node-boot/SPEC.md).

Notifications email, SNS and SES sends read their credentials from the JSON file `OSS_NOTIFICATIONS_ACCOUNTS` names (format in [docs/specs/notifications/SPEC.md](../../docs/specs/notifications/SPEC.md)); with it unset, those sends are refused.

The k-NN cache API serves `POST /_plugins/_knn/clear_cache/{index}` and keeps GET as a compatibility alias for earlier Rust clients. It releases local open shard handles and their memory charge; it leaves shared page-cache pages and in-flight searches intact. A warm clear reads nothing, while a cold clear opens shard zero to discover the shards before releasing it ([contract](../../docs/specs/knn-clear-cache-post/SPEC.md)).

Plugin SDK REST routes refuse a supplied `securitytenant` header or token
identity with typed 501 before the plugin handler reads the body or invokes the
SDK. The HTTP edge may still perform its existing bounded drain. The SDK carries
stored-principal attribution, without REST selection or token backend roles;
stored no-header calls and calls without an identity retain that contract
([contract](../../docs/specs/plugin-rest-context-refusals/SPEC.md)).

Multi-get security is checked after bounded body parsing: every requested name
and resolved alias target needs unrestricted `indices:data/read/mget` in one
policy snapshot. A denied name refuses the whole batch; DLS/FLS/masking and
unverifiable resolution are explicit 501 responses. It reuses the existing
policy cache and local audit queue, with no new store calls or polling. See
[security-multi-get](../../docs/specs/security-multi-get/SPEC.md).

Vector mappings require a published refresh while the tail indexer cannot
represent vectors. Scalar/text mappings retain existing tail-only visibility;
no defaults change. See `docs/specs/vector-refresh-publication`.

A vector refresh may now incur the existing segment/blob upload and commit
register write even when a tail grant is available, because vector tails are
not searchable. No per-index timer is added. Unpublished vector search and
booted newest-commit asks are separate, unqualified public surfaces.

