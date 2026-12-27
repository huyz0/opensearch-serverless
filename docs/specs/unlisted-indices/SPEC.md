# Unlisted indices: a serverless cluster beside a stock one

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) section 9: an index Java keeps in its cluster state only during hand-off. Its long-term home is a plain serverless cluster whose nodes (the **route nodes**) sit behind a dedicated serverless endpoint, serve the names their catalog holds, and send every other name to Java.

## Change

Built in slices. Each slice is a PR with its own criteria below.

1. **Fallback to Java** (this slice, AC-1 to AC-9). A serverless node with Java upstreams configured forwards to Java any request that names only indices its catalog does not hold. This slice decides R1 to R4 below.
2. **Refusals** (AC-10, AC-11). A request naming indices in both homes is refused by name. An unlisted create is refused while Java runs the security plugin.
3. **Release** (AC-12, AC-13). `POST /<index>/_serverless/release` on a route node runs ADR 0218 section 9's release order. The copy step belongs to the in-cluster migration work; this slice calls it.
4. **Health** (AC-14). A shadowed name, and a listed placeholder older than a bound, are reported in health.

Not changed: with no upstream configured (the default), a serverless node is today's node, request for request (creates bump no stripe), and `crates/node/tests/serverless_no_stock_actions.rs`, the no-stock test run and `check-mode-branches` pass unedited. The stock member and its front (`crates/node/src/stock/rest/`) do not change. No stock crate is used: the relay (`crates/node/src/plugin_proxy/relay.rs`) is plain HTTP.

## Decisions for slice 1

Decided 2026-12-26 by two independent reviews, one on feasibility in the code and one on operations, security and cost. They agreed on every choice. Where one added a rule the other did not raise, the rule is kept, since neither contradicts the other.

| | Decision | Why |
|---|---|---|
| R1 | **The upstream is a persisted, dynamic cluster setting `serverless.stock.upstream`:** one origin (scheme `http` or `https`, host, port; no path, no userinfo), normally an internal load balancer or DNS name for Java's HTTP. The name is resolved on each connect, and every change is logged. Trust for `https` is a node-local CA path. Hostname verification is on, and the route node presents no client certificate. `http` off loopback is refused once Java is known to run the security plugin. The request bound is the route node's own `http.max_content_length`. | Discovering nodes over HTTP needs credentials the route node does not have, and stock discovery runs over transport (`stock/rest/upstreams.rs`). Forwarding through the stock members adds a hop and a dependency, and funnels hundreds of route nodes through at most 256 members. One load balancer name is not node topology, so it does not go stale as stock-rest E2 feared of a node list. |
| R2 | **A router-level divert seam, `Router::with_divert`,** consulted in `oss-rest`'s connection loop before the guard, authorizer, request gate, cost scope and content checks, since Java judges a diverted request's credentials. A diverted request takes the fallback branch, with its body unread. It is also consulted when no route matches or only other methods do. **Never diverted:** a first path segment starting with `_`; `PUT /<name>` (a create is unlisted, ADR 0218 section 9); a name list with a pattern, `_all`, date math `<...>`, an exclusion `-name` or a `cluster:` prefix; a name or alias the catalog holds; a name starting with `.` (system, hidden, or mapped by a tenant namespace); an endpoint whose body may name other indices (`_msearch`, `_mget`, `_mtermvectors`); a `POST` other than a read endpoint (so `_search/point_in_time` stays here). A **write** (index, update, delete, `_bulk` on a path index) is diverted only when Java holds the name: a `HEAD /<name>` to Java carrying the client's `Authorization` answers `200`. Only a `404` serves it locally, so an auto-create makes an unlisted index. Java's `401` or `403` is answered as Java's; any other answer, or none, is a named `503`. A `200` or `404` is kept for one window and one origin. Questions in flight are bounded by `serverless.stock.max_forwards`. (Amended after the slice 1c code reviews: both found that forwarding on an unclear answer lets an ingest role without `indices:admin/get` auto-create on Java.) | Turning each handler's `index_not_found` into a forward means more than 40 sites, and a handler that has read the body cannot replay it. The `RequestHook` slot only refuses, the tenant hook already holds it, and it runs after the content checks (`crates/rest/src/namespace.rs`, `conn.rs`). Gating writes on Java's answer stops Java auto-creating stock indices from serverless traffic, which would rebuild the cluster-state growth the owner ruled out. It also closes the race in which a stale miss on node B creates a listed copy of a name node A just made unlisted: B's local create then fails on the catalog's put-if-absent and is served locally. |
| R3 | **(a), amended in slice 2 by two agreeing reviews:** an index named only in the body is served locally, and an item naming a name the catalog does not hold is auto-created only after Java's `HEAD /<name>` answers `404`. Every catalog create (explicit, auto-create, alias, derived target) asks Java first while the upstream is set (`CreateCheck` at `DescriptorStore::create`): `200` refuses it with a 400, anything but `404` refuses it as unavailable. **(b), slice 2b:** a forwarded path-index bulk is scanned as it streams; an action line naming another `_index` or a `pipeline` aborts the upstream connection before any of its bytes are sent, and `?pipeline=` or a body not sent as JSON lines is refused up front. A gzip or deflate body is inflated by the HTTP edge before the scan and sent inflated, so the scan reads what Java receives. | Following (a) as first written would break every `POST /_bulk` client that auto-creates serverless indices. A prefix peek cannot prove a body is unmixed, and nothing can be refused once bytes have gone, so each action line is held until checked. Decision and reasoning: the brief `unlisted-slice2-options.md` in the project files. |
| R4 | **Entries confirmed by change stripes,** as `IndexCache` confirms its own: a name read absent or present is kept with its stamp and confirmed by the stripe it hashes to at most once per window, so held traffic reads no register either. An absent entry is read again after 60 s whatever the stripe says, a backstop for a create no stripe recorded (a restore, a node that had not applied the setting yet). No lock is held across a read. On a node with an upstream set, **an index or alias create first bumps its stripe** and is refused when it cannot (one more read and swap per create, only there), so a create anywhere is seen everywhere within one window. Entries are bounded per stripe and reserved at start. Misses that need a register read are bounded per second by a persisted setting, with 429 past it. | A per-name TTL makes requests scale with stock names times nodes. Stripes scale with nodes and the window. Without the bump a create is never seen, because creates do not touch stripes today (`crates/meta/src/descriptors.rs`, `create`). |

Also from the reviews:
- The relay used by route nodes keeps connections pooled, with an idle timeout below Java's keep-alive. Today's `relay_agent` opens a connection and a TLS handshake per request.
- Only GET and HEAD are retried after a send.
- The bound on forwards in flight is a persisted setting.
- `Relay` and `Waiters` move out of `stock/` into `plugin_proxy/`, so a default build has them.
- `Authorization` is never logged. Java's audit log sees the route node's address.
- The divert decision runs before route-node authentication, while held names are authenticated locally.

## Acceptance criteria

- AC-1: With no upstream configured, a serverless node's answers and object-store request counts for the existing `crates/node/tests` suites are unchanged (no assertion edited), and a request for a missing index answers `index_not_found` as today.
- AC-2: With an upstream configured, `GET /<name>/_search` (JSON and YAML bodies), `GET /<name>/_doc/<id>`, `HEAD /<name>` and `GET /<name>/_mapping` for a name the catalog does not hold, and `PUT /<name>/_doc/<id>` and `POST /<name>/_bulk` for a name Java holds, reach the upstream with method, path, query, headers (credentials included) and body as sent. The upstream's status, headers and body come back unchanged (test against an in-process HTTP upstream).
- AC-3: The same requests for a name the catalog holds are served locally, and the upstream sees nothing.
- AC-4: A request that names a pattern, `_all`, date math, an exclusion, a `cluster:` prefix, or an alias the catalog holds is never diverted, and neither is `PUT /<name>` or a path whose first segment starts with `_`.
- AC-5: For an unheld name, after its first register GET, a node reads that name's register again only when the name's stripe names a change, and reads each stripe at most once per window (meter). An entry cache past its bound evicts and does not grow. A create on node A is served locally by node B within one window.
- AC-6: A write (`PUT /<n>/_doc/<id>`, `POST /<n>/_bulk`, update, delete) to a name neither home holds never creates an index on Java: the scripted upstream answers 404 to `HEAD` and receives no write. The write is served locally and makes an unlisted index. A write to a name Java holds is forwarded, and the `HEAD` answer is cached.
- AC-7: An upstream connect refused before a byte is sent gets a named 503. A request whose body was sent, other than GET or HEAD, is never replayed and gets a named 502. Forwards in flight are bounded by a setting, and past it a request gets 429. Misses that need a register read are bounded per second, and past it a request gets 429.
- AC-8: The forward path holds at most one relay chunk of body in memory, marked with a `// ALLOC:` bound. Connections to the upstream are pooled: N sequential forwards open fewer than N connections.
- AC-9: Changing `serverless.stock.upstream` takes effect without a restart, and clearing it restores AC-1's behaviour. With it unset, no divert lookup runs.
- AC-10 (slice 2): A request whose path names one held and one unheld index is refused with a 400 that names both homes. Nothing is forwarded or served.
- AC-11 (slice 2): While Java is known to run the security plugin, an unlisted create is refused by name. Java is checked by an unauthenticated `GET /_nodes/_local/plugins` (a 401 also counts as the plugin), at the first create after a period that is a persisted setting, one look at a time.
- AC-12 (slice 3): Release follows ADR 0218 section 9's order. A user delete during the copy leaves no catalog entry, and a delete between the catalog create and the Java delete removes the catalog entry by CAS (tests with a scripted upstream).
- AC-13 (slice 3): A released index is served by the route nodes with the same answers as before release (a rig run).
- AC-14 (slice 4): A name held by both homes, as seen on the divert path (a held name for which Java's `HEAD` also answered 200), and a listed placeholder past its bound, each show as a health warning, with no timer per index.
- AC-16 (slice 2): While the upstream is set, no index or alias is created here under a name Java's `HEAD` answers 200 for, whether by `PUT /<name>`, a write's or a bulk item's auto-create, or an alias; a name Java answers 404 for is created. Nothing is sent to Java but the questions. Dot names are not asked.
- AC-17 (slice 2b): A bulk forwarded on a path index Java holds reaches Java only whole when no action line names another `_index`, a `pipeline` or a parameter Java's parser does not read (escapes decoded, repeated keys refused, `delete` lines too). Otherwise no byte of that line is sent, the upstream connection is dropped before the body ends (no chunked terminator), the client's body is read to its end and the client gets a 400 on a connection that stays usable. A body the edge inflated is scanned as inflated, which is what Java receives. Any forwarded write naming `?pipeline=` is refused, and a bulk not sent as JSON lines gets `406`, before any body is sent. `/<name>/_bulk/stream` is never forwarded. On stock 3.10, a bulk cut short this way runs nothing (rig).
- AC-18 (slice 3a): A member holding a `hybrid` primary answers `indices:admin/block/add[s]` (`PUT /<index>/_block/write` on Java). It refuses unless the block of that id and uuid is applied. For a block at the write level it then waits until no write of the index that entered before the verify is in flight, then checks every acknowledged write is in the published commit, as a close's verify pass does. A write reaching a primary here under any index or cluster block at the write level (close 4, read_only 5, write 8, read_only_allow_delete 12, a cluster read-only) is refused as under a close, so none is acknowledged after the verify. This holds for every primary that was assigned when Java sent the verify: Java counts an unassigned primary as verified, and sends no verify at all for an index that already had the write block (`shards_acknowledged: false`). Release therefore requires `shards_acknowledged: true` with every primary started, or publishes each shard itself (slice 3c). On stock 3.10 with members, `PUT /<hybrid index>/_block/write` answers acknowledged with shards acknowledged, and a bulk after it is refused (rig).
- AC-15 (slice 3): After a release, the route nodes refuse writes to the released index's Java name until every route node has seen the catalog entry, so no late write is lost (from the migration design's review).

## Test plan

- AC-1: the existing suites are the test. A new test counts requests for a missing index with no upstream.
- AC-2 and AC-3: an in-process upstream records what it receives. Each test is seen failing before the router check exists.
- AC-5: the meter counts register GETs. It is seen failing with the cache disabled.
- AC-7 and AC-8 reuse the relay's tests and add the route-node cases.

## S3 request budget

- Forwarded or held read: one register GET the first time a node sees the name (an absent one again each 60 s), then 0. Stripe reads are at most 16 per node per window, made by the divert's own reader; they are not shared with the index cache's. For the fleet, at the default 5 s window, 300 route nodes, every stripe touched: 960 GET/s, a bound, not a rate. Register reads are bounded per node per second.
- Write to an unheld name: one Java `HEAD` per name per node per window, and no S3 request beyond the lookup above.
- Create on a node with an upstream: one stripe bump more (a conditional write).
- No upstream: unchanged.
- Idle: 0.

## Switch

The upstream setting. It is empty by default, so the feature is off. There is no downside when it is unset, so nothing else needs a switch.

## Risks

- A name created directly on Java can shadow nothing an unlisted index serves, because the catalog is checked first. A shadow is reported (AC-14).
- A write forwarded to a Java-held name could make Java auto-create another index through a path-index `_bulk` item naming `_index`, or a pipeline setting `_index`. The scan refuses the first, and every forwarded write naming `?pipeline=` is refused (AC-17). Still open: a Java index's own `index.default_pipeline` or `index.final_pipeline` can reroute `_index`, which is common in log ingest; the scan cannot see it, and route-node clients cannot set it because settings writes are not diverted. A health observer of Java's `action.auto_create_index` may come later.
- The scan refuses more than Java does, never less: comments, repeated keys, trailing data, a byte-order mark, a parameter Java does not read, or an action line over 64 KiB are refused, though Java would take some of them. A bulk sent as SMILE, CBOR or a vendor JSON type gets `406` from a route node, though Java takes it.
- A bulk served here whose items name a Java-held index gets that item refused by the create check (AC-16), not an auto-created shadow. The check asks Java `HEAD /<name>` only when the name is not already in the catalog, so a bulk that keeps naming new Java names costs one question each, bounded by `serverless.stock.max_forwards` (`429` beyond it).
- The create check is not atomic with Java: a `404` is kept for a window, and Java may create the name in between. The window's shadow is reported (AC-14), not prevented.
- A node that has not yet applied `serverless.stock.upstream` creates without asking. The setting is applied within one settings poll.
- Dot-prefixed names (`.ds-*` backing indices, system indices) are never asked about: a data stream is checked by its own name before its backing index is made.
- A read naming an index of each home is refused (AC-10). A client that sent such a read with `ignore_unavailable` before gets a `400` now, where it used to get the local half.
- Slice 3's release creates the released name in the catalog while Java still holds it, so release needs its own way past the create check. Designed in slice 3.
- A `200` kept for a window still sends writes to Java for up to that window after Java deletes the name, and a `404` kept may serve a write here for up to a window after Java creates it (AC-14 reports the shadow).
- Answers are kept by name, not by principal: a security plugin's filtered `404` would apply to every user for a window. AC-11 refuses security clusters.
- The question carries only `Authorization`: a client that authenticates to Java by cookie or a proxy header gets Java's `401` on the question and its write is refused.
- An unauthenticated flood of random names costs register reads. It is bounded per second (AC-7).
- A `_bulk` without a path index naming stock indices gets those items refused as `resource_already_exists_exception` through the serverless endpoint. Clients write stock indices through Java's endpoint.
- An upstream URL list is cluster topology in a setting, so it goes stale if Java's addresses change. That is why R1 is reviewed.
- Credentials go to Java as sent. The route node never adds its own.
