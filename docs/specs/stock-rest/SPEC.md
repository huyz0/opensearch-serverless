# Stock REST: a Rust stock member serves HTTP (M2-E)

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) ("Milestones, ordered for value"): a `hybrid` or `ebs` index is written and searched through any node, Java or Rust. This slice is the Rust node's half of "any node": its HTTP listener, the few requests it answers itself, and the forwarding of everything else to a Java node. It carries the stock member's AC-11 ([stock-member](../stock-member/SPEC.md)), moved here by the 2026-12-25 amendment.

## Context

- The member (`crates/node/src/stock/`) holds the applied stock `ClusterState` (`oss-stock-cluster-state`), answers the coordination and nodes-level transport actions, and binds no HTTP today.
- Once M2-C (shard lifecycle) and M2-D (shard-level actions) land, a Java coordinator serves every request on every index: it sends shard-level actions to the Rust holder of a `hybrid` shard. So a Rust front that forwards to a Java node already gives "write and search through any node", and answers exactly as Java does.
- `crates/node/src/plugin_proxy.rs` is a bounded, streaming HTTP reverse proxy to Java upstreams (ADR 0046): one 16 KiB chunk a request, hop-by-hop and forgeable headers dropped, a retry only when nothing was sent, no object-store request.

## Decisions

Decided by two independent reviews and a tie-break (2026-12-25). Reviewers were given the options and the code, not a preferred answer.

| | Decision | Both reviews | Why |
|---|---|---|---|
| E1 | An unserved request reaches the cluster by an **HTTP reverse proxy to a Java node**, the plugin proxy's relay made reusable | agree | The answer is Java's own, so parity holds by construction; the top-level transport actions would mean porting every REST handler's parsing and every response's XContent. |
| E2 | The Java HTTP addresses come from **nodes info** (`cluster:monitor/nodes/info`, metrics `http`, `settings`, `plugins`) sent to the Java nodes of the applied `DiscoveryNodes`, refreshed only when membership changes; no configured list | agree | A list of Java addresses is cluster topology, not a node-local value, and goes stale; a configured list would be a new env knob. Until the first answer, a request gets a named 503. The answer also gives `http.max_content_length` (the relay's request bound, no new knob), the scheme, and the plugin list (E8). Non-manager Java nodes are preferred. |
| E3 | **Served natively in M2: only index create (E6) and the `local=true` reads (E7).** Everything else is forwarded, `hybrid` targets included | agree (one review adds: native `hybrid` serving later behind an index setting, off by default until M2-F measures it) | Native serving needs Java's target expansion (aliases, wildcards, hidden and closed indices, data streams, alias filters), the search reduce and its rendering (`_shards`, scores) to match exactly; a full stock coordinator would need a query-builder encoder for every query (`search_shard/write.rs` encodes only `match_all`). A native path is a follow-up that must measure a win. |
| E4 | When native serving comes, it reaches a `hybrid` shard through **M2-D's stock shard-level actions** to the holder the routing table names, in process when local | agree | One shard protocol, the one M2-D's parity tests already cover; `internal:serverless/*` is not on a member's action table, and the profile's `ShardDirectory` is not built. |
| E5 | **`_bulk` is always forwarded** | agree | Failing a stock item Java would accept is a different answer; a native splitter needs buffering or an in-order rebuild for no M2 value. Forwarding streams with bounded memory. |
| E6 | **Index create: rewrite the body and forward over HTTP, narrowed.** `index.serverless.storage.mode: hybrid|ebs` becomes the marker `index.routing.allocation.require.oss_storage_<mode>: true` plus `index.auto_expand_replicas: 0-all` and `index.unassigned.node_left.delayed_timeout: 0`; **any other `index.serverless.*` key at create is refused by name**; `ebs` with Rust nodes in fewer than three zones (counted from the applied `DiscoveryNodes` attributes) is refused with that reason | agree | The Java node parses, validates and authorizes, so its errors match. Accepting only the mode, which the marker carries whole, means no descriptor write at create: no crash window between create and descriptor, no shard opened before its descriptor exists, no object-store request. The slice brief's "create-index transport action" is replaced by this. Setting other `index.serverless.*` keys after create is a follow-up. |
| E7 | Default (no `local`): **forwarded**. `local=true`: **`_cluster/health` rendered natively** from the applied routing table (`ClusterStateHealth`); **`_cluster/state` rendered natively for the metrics already decoded without customs** (`version`, `state_uuid`, `cluster_uuid`, `master_node`, `nodes`, `blocks`, `routing_table`, `routing_nodes`); a request whose metrics include `metadata` (so also `_all`) is refused naming it, later naming each custom not rendered; never forwarded. **`_cat/nodes` is always forwarded** | health and `_cat/nodes` agree; `_cluster/state` split, tie-break chose native | `local=true` means "this node's applied state": it is how an operator sees that a node lags or is cut off. A Java node's state there would hide exactly that, a wrong answer. Full `metadata` rendering (mappings, settings, about 18 customs) is much porting for no M2 value. `_cat/nodes` fans stats out to every node anyway. ADR 0218's note "local=true reads the member's applied state" stands. |
| E8 | **While nodes info shows the security plugin, everything is forwarded**, the native `local=true` reads and create rewrite included (the rewritten create still forwards the client's credentials). With `https` upstreams the listener refuses to bind plaintext | agree | Serving without the plugin's authentication, DLS, FLS and index permissions answers wrong. Moot until the member joins a cluster with transport TLS, but the trigger is built now. |

Rejected: a configured upstream list; the top-level transport actions; a native `_bulk` splitter; a create-index transport codec; forwarding `local=true` reads.

## Change

- **Listener.** In stock mode the member binds `oss-rest`'s server on `serverless.node.http_addr` (`OSS_HTTP_ADDR`, the node-local bootstrap key a serverless node already reads). Unset: no listener, today's member. The router is built in `crates/node/src/stock/rest/`, reached through one hook line in `stock/mod.rs`, and holds only stock-mode routes.
- **Forwarding.** Every request no native route takes, including unknown paths, `HEAD`, a method a native route does not have, and paths past the router's segment limit, goes to the relay, its body and media type as sent and its answer unfiltered (`filter_path` is the Java node's). As built in step 2 the relay waits a fixed 300 s for an answer, not the request's own `timeout`, and forwarded requests and waiting local reads have their own worker bounds (see step 2).
- **Upstreams.** From nodes info as in E2, kept in memory; each node of the applied state is asked once when it joins. Any request that refused the connect before a byte was sent goes to the next upstream; a request whose body was sent is never replayed and gets a named 502. As built, the scheme is always `http` and every Java node serving HTTP is an upstream, dedicated managers included (E2's `settings` metric and non-manager preference are not built; see step 2).
- **Native.** Create (E6), `_cluster/health?local=true`, `_cluster/state[/metrics]?local=true` (E7).
- **Advertised.** Once the listener is up, the member's nodes-info answer carries its HTTP address, so `_nodes/http` and sniffing clients see it.

## Built in three steps

1. **Local reads** (AC-8, AC-9, AC-13): the listener, reads from the applied-state slot (`stock/committed.rs`, which the coordination thread fills with each state applied and the manager it follows); from when the member stops following the manager its applied state names until it applies a state from the one it follows now, the reads answer the state a Java node applies on losing its manager (no manager, the no-cluster-manager block; `stock/rest/view.rs`), and the native `local=true` reads. Every request that would be forwarded answers a named 503 (`stock_forward_unavailable_exception`) instead, and a path no route matches gets `oss-rest`'s own no-handler answer, until step 2. Two limits hold until step 2: the listener binds only a loopback address (the reads answer without the cluster's security plugin; another address logs a warning and serves no HTTP; so does a failed bind, so a member whose `network.host` or `http.port` names a taken port still follows its cluster), and a bounded number of local reads may wait at once (`wait_for_*`, `wait_for_metadata_version`; half the workers in step 1, 4 of 16 from step 2): a wait past that gets 429 `rejected_execution_exception`, where Java parks the wait on an observer and holds no thread. A stopping node ends every wait at once.
2. **Forwarding** (AC-2 to AC-6, AC-10, AC-11): `oss-rest`'s `Router::with_fallback` (none unless set, so a serverless router is unchanged) sends every request no route takes to the relay, which the plugin proxy now shares (`plugin_proxy/relay.rs`). The fallback takes any media type and leaves `filter_path` to the node that answers; a path under a deprecated prefix that no route takes goes to the fallback.
   - **Upstreams** (`stock/rest/upstreams.rs`): the member asks each other node of the applied state for its `http` and `plugins` info over transport, once when the node joins (a restarted node is a new one); a node that does not answer is asked again after 5 s, doubling to 5 min, and only it. A node whose build is a Rust node's is never an upstream, so members never forward to each other. The upstreams are the Java nodes' HTTP publish addresses; the body bound is the smallest `http.max_content_length`.
   - **The relay** builds each target from the upstream's scheme and authority and the request's path and query: a target that is not a path (`@host/x`, `host:1/x`) is refused with 400, never joined onto the upstream. Hop-by-hop, `proxy-*` and client-address headers are dropped, as the plugin proxy does, and so is `Content-Encoding`: a gzip or deflate body was inflated on the way in and goes on as read. The relay never uses a proxy from the environment. A connect waits 3 s; a node that refused one is tried after the others for 5 s. An answer waits 300 s, then a named 504.
   - **Security.** A Java node with the `opensearch-security` plugin installed makes the member forward every request, local reads included, so the plugin judges each one; once seen, that holds for the life of the process. Until every other node has answered, the plugin's absence is not taken as known: a local read is then answered only on a loopback listener, elsewhere with the named 503. This lifts step 1's loopback-only listener. Not built: an upstream serving HTTPS (`plugins.security.ssl.http.enabled`) is called over plain HTTP and the request fails with the named 502, so a cluster with HTTP TLS is not served yet; and the member must not be listed as one of the security plugin's internal proxies, or a client could name a user through it.
   - **Bounds.** 16 HTTP workers: at most 4 local reads wait and at most 10 requests are forwarded at once (429 past either), so 2 workers are always free; the listener refuses a body over 100 MiB itself, so a Java `http.max_content_length` above that is not reached. A forwarded request waits at most 300 s for its answer (a named 504 after), and a connect at most 3 s; a node that refused a connect is tried last for 5 s. Nodes are asked for their HTTP section 8 at a time, and while a node that joined has not answered, local reads off loopback answer the named 503.
   - The member's own HTTP address in its nodes-info answer (AC-12) is the stock-mode thread's `stock/nodes.rs`, and follows.
3. **Create** (AC-1, AC-7). Create now follows M2-B's catalog (PR 2164): `catalog::marker::create_settings` gives the stock settings and a settings record, written with `Catalog::write_record` (one PUT) before the create is forwarded. This replaces E6's "no descriptor write"; E6's narrowing and refusals stand.

Found while porting the reads, from Java 3.10.0's sources and the recorded states:
- Java orders the keys of `indices`, `nodes` and `blocks.indices`, and the `routing_nodes` lists, by `HashMap` iteration: `String.hashCode`, a table of 16 doubled past three quarters full, insertion order within a bucket. `rest/java_order.rs` ports that for a map read from the wire; a Java node whose map grew another way (diffs, copies) can list the same keys in another order.
- `expected_shard_size_in_bytes` of -1 is not rendered; a node holds its primaries, then its replicas.
- A shard whose unassigned info carries a failure is refused by name: rendering it needs Java's `detailedMessage` over the exception chain, and `oss-transport` keeps neither the class names nor a file-system exception's fields. A follow-up.
- `wait_for_metadata_version` that times out: Java builds a response with no state and then fails rendering it. The member answers `{"wait_for_timed_out":true,"cluster_name":...}`.
- Before its first state the member answers a named 503 at once; a Java node answers from its initial state (red, no manager).
- Comma lists split as Java's `split(",")`: nothing trimmed, only trailing empty parts dropped.
- Still stricter than Java, to follow: time values go through the node's own parser (no `-1`, no upper-case units), and Java's deprecation `Warning` headers are not sent.
- A Java map that shrank through diffs can iterate in another order than one read whole; the member orders as a map read whole.

## Needs from files this slice does not own

Asked of their owners before the build; none changes serverless behaviour. The first two and the read side of the third landed with step 2; the member's HTTP section in its nodes-info answer is the stock-mode thread's, and follows.
- `oss-rest` router: a fallback handler taken when no route or prefix matches (covering method mismatch and paths past `MAX_SEGMENTS`). `Router::prefix` refuses an empty prefix today.
- `crates/node/src/plugin_proxy.rs`: the relay extracted to a `pub(crate)` form with its error names parameterised; the plugin proxy's tests pass unedited.
- `oss-stock-wire` `nodes/info`: the read side of `NodeInfo` for the `http`, `settings` and `plugins` sections (today write-only, HTTP written absent); and the member's `stock/nodes.rs` writing its HTTP section (stock-mode thread).

## Not changed

A serverless node's routes, handlers, action table and request counts; `crates/node/tests/serverless_no_stock_actions.rs`, the no-stock test run and `check-mode-branches` pass unchanged. The member's transport side. No object-store request from anything in this slice.

## Acceptance criteria

- AC-1: in the rig, through the Rust node, the M2-D comparison script's requests (`_bulk`, `GET _doc`, `_mget`, `_search` with query, sort and the aggregations D3 covers) answer byte for byte as through a Java node after normalising `took`, for a stock index and for a `hybrid` index with the same documents.
- AC-2: an unknown path, a `HEAD`, a method a native route lacks, a path past the router's segment limit and a `/_plugins/...` path each get the same status and body through the Rust node as through a Java node.
- AC-3: a body one byte over the Java nodes' `http.max_content_length` gets the 413 Java returns; a 50 MiB `_bulk` through the Rust node raises its resident memory by at most 2 x 16 KiB per concurrent request plus a fixed bound stated in VERIFIED.md.
- AC-4: zero object-store requests for forwarded requests, native reads and nodes-info refreshes (counted); over 1,000 publications with no membership change, zero nodes-info requests.
- AC-5: with no Java address known, a request gets a named 503; a Java upstream that refuses the connect is skipped and a GET succeeds through the next; a POST whose body was sent is not replayed and gets a named 502; a Java node that joins is an upstream after the publication that adds it, one that leaves is never tried again.
- AC-6: `_cluster/health?wait_for_status=green&timeout=60s` on a yellow cluster answers as through a Java node, after the same wait, not a relay timeout. A wait longer than the relay's bound (step 2, Bounds) answers the relay's named timeout.
- AC-7: a create with `index.serverless.storage.mode: hybrid` through the Rust node gives, through a Java node, `GET <index>/_settings` equal to an index created through Java with the marker, `auto_expand_replicas: 0-all` and `delayed_timeout: 0`; a create with another `index.serverless.*` key is refused naming it; an `ebs` create with Rust nodes in fewer than three zones is refused naming the zone count.
- AC-8 (stock-member AC-11, `_cluster/health`): over 1,000 publications, `_cluster/health?local=true` on the Rust node equals the manager's `_cluster/health` at the same state version, after normalising node-local fields.
- AC-9 (stock-member AC-11, `_cluster/state`): for recorded 3.10.0 states, each of the eight E7 metrics rendered by Rust equals Java's rendering of the same state (fixture); in the rig, `GET _cluster/state/<metric>?local=true` on the Rust node equals a Java node's `local=true` answer at the same version; `_cluster/state?local=true` and `_cluster/state/metadata?local=true` are refused naming `metadata`; no `local=true` request is forwarded (counting upstream) unless the cluster runs the security plugin (AC-11); with publications to the member held back, its `local=true` version is behind the manager's.
- AC-10 (stock-member AC-11, `_cat/nodes`): `GET _cat/nodes` through the Rust node equals a Java node's answer for the same state, and lists the Rust node.
- AC-11: with the security plugin in the nodes-info plugin list, every request is forwarded (counting upstream), and 401/403 for missing, wrong and read-only credentials match a Java node's.
- AC-12: `_nodes/http` through a Java node lists the Rust node's HTTP address once its listener is up.
- AC-13: a serverless node's routes are unchanged (golden-response tests), and the serverless pins (action table, no-stock run, `check-mode-branches`) pass unedited.

## Test plan

- AC-2 to AC-6, AC-11: in-process tests with a member over the scripted manager and a local fake Java HTTP upstream that counts and records requests; AC-3's memory by the node's budget accounting.
- AC-7 to AC-10, AC-12, and AC-1: stock-rig tests, ignored by default, run in the slice's evidence; AC-1 after M2-C and M2-D land.
- AC-9's fixture: Java's `ClusterState.toXContent` per metric for the recorded states, recorded beside the slice-A fixtures.
- AC-13: the existing golden and pin tests.

## Follow-ups

- Native serving of requests whose every target is `hybrid`/`ebs` (E3, E4), behind an index setting off by default, turned on only when M2-F measures a win over forwarding; M2-F labels the through-Rust numbers as forwarded until then.
- Setting `index.serverless.*` keys after create, with the catalog re-reading the descriptor when they change.
- `_cluster/state?local=true` `metadata`, custom by custom.
- Rendering an unassigned shard's failure (`ExceptionsHelper.detailedMessage`), which needs the exception class names and file-system exception fields from `oss-transport`.
- Passing the client's address to Java's security IP rules and audit through a trusted-proxy header.
