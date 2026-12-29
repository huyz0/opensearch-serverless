# Architecture decision records

One file per decision: `NNNN-short-title.md`, numbered in order, never renumbered or deleted. ADRs written on the long-lived `feature/ebs-mode` branch start at 0900, so they never collide with `main`'s numbers when the branch lands. A decision that is overturned stays, with its status changed to `Superseded by NNNN`.

**When one is required:** a PR that touches blob formats, durability or fencing, a new workspace crate, public API, the S3 request pattern, a default, or security links an ADR or adds one (`scripts/check-pr.py`). A third-party dependency change alone does not ([ADR 0002](0002-runtime-dependencies.md)). A new ADR starts as **Proposed**.

**Who accepts:** the thread that wrote it, after an independent review (a separate review thread or subagent given the ADR and [principles.md](../principles.md), not the author's reasoning) finds that it keeps the owner's core requirements: S3 request cost, bounded memory, scalability (requests scale with nodes and bytes, idle indices free), durability and fencing, and OpenSearch compatibility. The status line names the review: `Accepted after independent review, <date>`. An ADR that trades any of those away, or that the review cannot clear, stays Proposed and goes to the owner. The owner's rule, 2026-11-16.

Each record has: **Status** (Proposed, Accepted, Superseded), **Context** (the forces, with numbers where they exist), **Decision**, **Consequences** (what gets easier, what gets harder, what it rules out).

| ADR | Title | Status |
|---|---|---|
| [0001](0001-strangler-and-crate-layout.md) | Strangler beside the Java shell, layered crates | Accepted |
| [0002](0002-runtime-dependencies.md) | lucene-rust is the only code dependency; hsearch and pstore are references | Accepted |
| [0003](0003-apache-2-licence.md) | Apache License 2.0 | Accepted |
| [0004](0004-bounded-memory-and-streaming.md) | Bounded memory and streaming on every path | Accepted |
| [0005](0005-io-model.md) | Blocking object-store I/O, and a small S3 client of our own | Accepted |
| [0006](0006-http-stack.md) | A small blocking HTTP/1.1 server of our own, on a bounded worker pool | Accepted |
| [0007](0007-registers.md) | Registers by compare-and-swap, the Java's wire format and file lock | Accepted |
| [0008](0008-metadata-crate.md) | A metadata crate between the stores and the roles | Accepted |
| [0009](0009-unsafe-when-guaranteed-safe.md) | `unsafe` in any crate, only when guaranteed safe | Accepted |
| [0010](0010-one-home-per-rule.md) | One home per rule, and a harness that checks itself | Accepted |
| [0011](0011-cluster-config-flat-form.md) | The cluster config register written in the flat settings form | Accepted |
| [0012](0012-index-deletes-and-reclaim.md) | Index deletes finish through a reclaim queue, and purge a shard by listing it | Accepted |
| [0013](0013-settings-registry.md) | Settings as typed definitions, collected into one registry at build time | Accepted |
| [0014](0014-open-indexes-pool.md) | Open indexes charged to a pool of their own, least recently used closed first | Accepted |
| [0015](0015-cluster-crate-and-node-leases.md) | A cluster crate beside the metadata crate, and node leases on registers | Accepted |
| [0016](0016-native-transport-and-early-revoke.md) | OpenSearch's native transport, ported, and early revocation of a refused peer | Accepted |
| [0017](0017-mappings-and-documents-as-the-java-reads-them.md) | Mappings and documents read as the Java reads them; what the writer cannot index stays with a Java writer | Accepted |
| [0018](0018-tail-overlay-in-the-reader.md) | The reader searches pushed, unpublished writes through one small in-memory segment beside the commit | Accepted |
| [0019](0019-document-indexing-crate-below-reader-and-writer.md) | Turning a document into Lucene fields moves to a crate below the reader and the writer | Accepted |
| [0020](0020-janitor-crate.md) | The janitor is a crate beside the reader and the writer | Accepted |
| [0021](0021-proactive-takeover-from-the-node-log.md) | Proactive takeover reads the dead node's log, not a registry of its shards | Accepted |
| [0022](0022-nested-bucket-aggregations.md) | Nested bucket aggregations: one engine tree, a total bucket bound, a product-aware reservation | Accepted |
| [0023](0023-routing-stored-in-engine-documents.md) | A routed document stores its routing as a `_routing` field in the segment | Accepted |
| [0024](0024-node-packs-in-the-writer.md) | Node packs in the writer: one PUT for the segments a node publishes together | Accepted |
| [0025](0025-node-pack-collection.md) | Node pack collection | Accepted |
| [0026](0026-bucket-manifests-in-the-writer.md) | Bucket manifests in the writer: the shell's register, written as JSON first | Accepted |
| [0027](0027-hibernating-idle-writers.md) | An idle writer hibernates: engine closed, head kept | Accepted |
| [0028](0028-orphan-shard-sweep.md) | Orphan-shard sweep: an opt-in, default-off backstop that lists one key per shard prefix | Accepted |
| [0029](0029-giving-back-a-hibernated-head.md) | A hibernated shard gives its head back after a longer sleep | Accepted |
| [0030](0030-writer-shard-cap.md) | A writer node holds at most a set number of shards and lets an idle one go to open the next | Accepted |
| [0031](0031-document-sets.md) | Templates and pipelines are document sets behind one marker register | Accepted |
| [0032](0032-commit-push-in-a-booted-node.md) | A booted node pushes commits, and its own reader follows its own writer | Accepted |
| [0033](0033-retry-after-on-a-refused-write.md) | A refused single-document write carries a Retry-After read from the write limiter | Accepted |
| [0034](0034-writer-hand-off.md) | A writer node nearly at its cap, or far above the fleet's mean, hands idle shards to a member with room | Accepted |
| [0035](0035-the-tail-overlay-is-on-by-default.md) | The tail overlay is on by default | Accepted |
| [0036](0036-headroom-and-pinned-indexes.md) | A writer node can clear room in bursts and can pin indexes it never lets go of | Accepted |
| [0037](0037-per-index-store-usage.md) | The store counts its requests per index in a ledger beside the meter | Accepted |
| [0038](0038-snapshots-read-first.md) | Snapshots arrive read-only first, over the shell's records, behind a switch | Accepted |
| [0039](0039-knn-vectors-in-the-segment.md) | A `knn_vector` is written into the segment as the stock k-NN plugin writes it | Accepted |
| [0040](0040-repository-registration.md) | Repositories are registered and removed over REST, the Java's way, before snapshots are taken | Accepted |
| [0041](0041-tenant-cost-levels.md) | A tenant's cost is held to a budget by levels, in observe mode unless set to enforce | Accepted |
| [0042](0042-snapshots-taken-shallow-first.md) | Snapshots are taken shallow first, in the Java's protocol, behind the switch | Accepted |
| [0043](0043-security-configuration-as-document-sets.md) | Security configuration is five document sets, enforced at the edge from a node cache | Accepted |
| [0044](0044-ingest-pipelines-in-the-write-path.md) | Ingest pipelines run in the write path through a per-request hook, behind a switch | Accepted |
| [0045](0045-shallow-snapshot-restore.md) | A shallow snapshot is restored by copying its files into a new index, in the Java's order | Accepted |
| [0046](0046-plugin-requests-are-proxied-to-java-nodes.md) | Requests for plugins that are not ported are proxied to Java nodes, behind a setting | Accepted |
| [0047](0047-search-slots.md) | Searches are admitted in order by a slot gate that shapes who waits, behind a setting | Accepted |
| [0048](0048-retiring-a-node.md) | A node told to stop publishes its shards and gives their heads back | Accepted |
| [0050](0050-writes-to-one-shard-share-a-commit-window.md) | Writes to one shard share a commit window: the slot lock is released before the wait | Accepted |
| [0051](0051-authorization-at-the-route-by-action-table.md) | Authorization is decided at the route, from an action table, by the names in the path | Accepted |
| [0052](0052-extension-modules-on-a-wasm-abi.md) | Extension modules are sandboxed WASM on a bytes-in, bytes-out ABI, content-addressed in the store; no point is wired yet | Accepted |
| [0053](0053-the-analyzer-extension-point.md) | The analyzer point: an index pins a WASM module as a named analyzer at creation; every node runs it or refuses | Accepted |
| [0054](0054-parsed-mappings-are-shared-by-content.md) | Parsed mappings are shared across shards by content, in memory; the descriptor keeps its mapping inline | Accepted |
| [0055](0055-proactive-takeover-reapers-are-nodes-of-this-build.md) | Proactive takeover picks its reapers only among live nodes of this build | Accepted |
| [0056](0056-over-share-searches-wait-off-the-workers-in-a-bounded-queue.md) | A tenant's searches over its share of the workers wait off the workers in a bounded queue, and are refused with 429 past its size | Accepted |
| [0057](0057-a-rust-owner-answers-the-java-search-shard-action.md) | A Rust owner answers the Java search-shard action for a shard it writes, over a decoded subset of the request | Accepted |
| [0058](0058-modern-protocols-front.md) | HTTP/2, HTTP/3 and gRPC are served by an in-process front that bridges to the HTTP/1.1 server | Accepted |
| [0059](0059-the-writer-merges-a-shards-small-segments.md) | The writer merges a shard's small segments, behind a setting | Accepted |
| [0060](0060-stock-snapshot-restore-reads-a-source-repository.md) | A stock snapshot is restored by reading its repository through a source store | Accepted |
| [0061](0061-a-request-reports-its-own-store-requests.md) | A request that asks reports the store requests it made, in a response header | Accepted |
| [0062](0062-a-snapshot-is-exported-to-a-stock-repository-by-copying.md) | A snapshot is exported to a stock repository by copying the shard files | Accepted |
| [0063](0063-a-restore-may-run-in-the-background.md) | A restore may run in the background, behind a setting | Accepted |
| [0064](0064-commits-are-staged-and-checkpointed.md) | A routine publish stages its commit, and the register is written as a checkpoint | Accepted |
| [0065](0065-a-snapshot-captures-the-aliases-of-its-indices.md) | A snapshot captures the aliases of its indices, and a restore may bring them back | Accepted |
| [0066](0066-a-partial-snapshot-records-the-shards-it-could-not-capture.md) | A partial snapshot records the shards it could not capture, and a restore may bring it back | Accepted |
| [0067](0067-nested-objects-are-child-documents-in-the-parents-block.md) | A nested object is a child document in its parent's block | Accepted |
| [0068](0068-a-snapshot-captures-the-global-state-it-is-asked-for.md) | A snapshot captures the global state it is asked for, and a restore may bring it back | Accepted |
| [0069](0069-painless-source-compiles-in-rust-with-java-classes-as-functions.md) | Painless source compiles in Rust, and Java classes are Rust functions | Accepted |
| [0070](0070-each-crate-builds-its-integration-tests-as-one-binary.md) | Each crate builds its integration tests as one binary | Accepted |
| [0071](0071-learning-to-rank-is-ported-natively.md) | Learning to rank is ported natively to the reader; it is no longer proxied | Accepted |
| [0072](0072-tasks-are-node-local-memory-with-no-blob-requests.md) | Tasks live in node memory, bounded, with no blob requests | Accepted |
| [0073](0073-stored-painless-scripts-resolve-through-a-ttl-cache.md) | A stored script named by id resolves through a per-node cache checked once a TTL | Accepted |
| [0074](0074-a-joining-reader-ramps-its-own-share-of-shards.md) | A joining reader ramps its own share of shards, bounded by a floor and a ceiling in time | Accepted |
| [0075](0075-alerting-is-ported-natively.md) | Alerting is ported natively; it is no longer proxied | Accepted |
| [0077](0077-index-state-management-is-ported-natively.md) | Index State Management is ported natively; it is no longer proxied | Accepted |
| [0078](0078-anomaly-detection-is-ported-natively.md) | Anomaly detection is ported natively; a scheduled, stateful port with a model written here | Accepted |
| [0079](0079-ml-commons-is-ported-natively.md) | ML Commons is ported natively to Rust; it is no longer proxied | Accepted |
| [0080](0080-one-plugin-system-three-tiers.md) | One plugin system, three tiers: native, WASM and gRPC, behind one manifest, point contract and failure rule | Accepted |
| [0081](0081-notifications-is-ported-natively.md) | Notifications is ported natively; channel configs are document sets with a derived catalogue, and a send costs no store request inside a TTL | Accepted |
| [0082](0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md) | SQL and PPL are ported natively, with our own parsers, one logical plan and a planner that pushes down into the search path | Accepted |
| [0084](0084-asynchronous-search-is-a-native-plugin-over-node-local-jobs.md) | Asynchronous search is a native plugin over node-local jobs; its results are memory only | Accepted |
| [0085](0085-cross-cluster-replication-copies-published-segments-between-object-stores.md) | Cross-cluster replication copies published segments from the leader's object store | Accepted |
| [0086](0086-knn-engines-and-models-are-native.md) | The k-NN engines, models and training are native; Faiss and NMSLIB names are served in stages | Accepted |
| [0087](0087-knn-ivf-and-pq-search-from-a-shared-model.md) | IVF and PQ k-NN search serve model-mapped fields from lucene-rust's IVF files, with the model's centroids and codebooks shared per node | Accepted |
| [0088](0088-observability-is-ported-natively.md) | Observability objects are ported natively over a document set | Accepted |
| [0089](0089-report-definitions-are-ported-natively.md) | Report definitions are ported natively over a document set; rendering stays out of the node | Accepted |
| [0090](0090-single-document-errors-name-their-root-cause.md) | A refused single-document write names its root cause as stock does | Accepted |
| [0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md) | A token-authenticated request carries an identity, with backend roles from the token | Accepted |
| [0092](0092-background-work-calls-the-nodes-own-routes-in-process.md) | Background work calls the node's own routes in process | Proposed |
| [0093](0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md) | OIDC signing keys come from a background fetch, never from the request path | Accepted |
| [0094](0094-ldap-authentication-is-a-bounded-native-bind-and-search.md) | LDAP authentication is a bounded native bind and search | Accepted |
| [0095](0095-document-level-security-filters-at-the-route-fail-closed.md) | Document-level security filters at the route and fails closed | Accepted |
| [0096](0096-torchscript-models-run-in-a-worker-process.md) | TorchScript models run in a worker process | Accepted |
| [0097](0097-field-level-security-by-exclude-list-hides-source-and-refuses-references.md) | Field-level security by exclude list hides the source and refuses references | Accepted |
| [0098](0098-audit-events-go-to-a-bounded-queue-and-a-local-sink.md) | Audit events go to a bounded queue and a local sink | Accepted |
| [0099](0099-a-verified-client-certificate-reaches-the-server-in-a-header-only-the-edge-can-set.md) | A verified client certificate reaches the server in a header only the edge can set | Accepted |
| [0100](0100-the-requested-tenant-is-checked-at-the-guard-and-read-only-tenants-refuse-writes.md) | The requested tenant is checked at the guard and read-only tenants refuse writes | Accepted |
| [0101](0101-masked-fields-return-a-keyed-digest-and-are-refused-as-references.md) | Masked fields return a keyed digest and are refused as references | Accepted |
| [0102](0102-write-path-speedups-that-change-no-byte-and-no-request.md) | Write-path speedups that change no byte on disk and no request | Accepted |
| [0103](0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md) | One job framework: scheduled runs are node tasks, claimed through the schedule registry | Accepted |
| [0104](0104-the-write-log-window-is-100-ms-by-default.md) | The write-log window is 100 ms by default | Accepted |
| [0105](0105-discovery-is-a-provider-with-s3-leases-and-kubernetes-built-in-and-a-plugin-point.md) | Discovery is a provider: S3 leases by default, Kubernetes built in, and a `membership` plugin point | Accepted |
| [0106](0106-the-write-log-window-lengthens-to-hold-a-put-rate-budget.md) | The write-log window lengthens to hold a PUT-rate budget | Accepted |
| [0107](0107-a-writer-hands-busy-shards-to-their-placement-owner.md) | A writer hands busy shards to their placement owner | Accepted |
| [0108](0108-a-moving-shard-is-opened-before-its-head-changes-hands.md) | A moving shard is opened before its head changes hands | Accepted |
| [0109](0109-a-search-skips-cold-shards-its-digest-rules-out.md) | A search skips the cold shards a pruning digest rules out, and caps the cold shards it opens | Accepted |
| [0110](0110-adaptive-shards-split-online-from-the-published-commit.md) | Adaptive shards split online from the published commit | Accepted |
| [0111](0111-a-commit-manifest-carries-its-live-document-count.md) | A commit manifest carries its live document count | Accepted |
| [0112](0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md) | Percolator queries are analysed at index time through an injected analyser | Accepted |
| [0113](0113-membership-state-moves-between-peers-first-heartbeats-and-a-lease-anchor-second.md) | Membership state moves between peers first; heartbeats and a lease anchor come second, behind stated guards | Accepted (stage 1) |
| [0114](0114-ranged-gets-that-miss-the-page-cache-are-hedged-behind-a-setting.md) | Ranged GETs that miss the page cache are hedged behind a setting | Accepted |
| [0115](0115-a-hybrid-query-is-fused-at-the-coordinator-over-one-shard-open.md) | A hybrid query is fused at the coordinator, over one shard open | Accepted |
| [0116](0116-the-index-default-search-pipeline-is-read-from-the-plan.md) | The index default search pipeline is read from the plan | Accepted |
| [0117](0117-document-apis-resolve-an-alias-fresh-and-fence-its-member.md) | Document APIs resolve an alias fresh and fence its member | Accepted |
| [0118](0118-a-replica-count-is-accepted-and-ignored-by-default.md) | A replica count above 0 is accepted and ignored by default | Accepted |
| [0119](0119-index-templates-and-ingest-pipelines-are-served-by-default.md) | Index templates and ingest pipelines are served by default | Accepted |
| [0120](0120-the-janitor-reuses-its-pin-snapshot-across-passes.md) | The janitor reuses its pin snapshot across passes, behind a setting default off | Accepted |
| [0121](0121-a-node-reads-a-dead-lease-less-often-unless-it-may-reap-it.md) | A node reads a dead lease less often unless it may reap it, behind a switch default off | Accepted |
| [0122](0122-dashboards-login-routes-report-tenancy-off.md) | The Dashboards login routes report tenancy off | Accepted |
| [0123](0123-the-width-of-a-searchs-shard-fanout-is-a-setting.md) | The width of a search's shard fan-out is a setting, default unchanged | Accepted |
| [0125](0125-whoami-and-health-answer-any-signed-in-caller.md) | whoami and health answer any signed-in caller | Accepted |
| [0124](0124-sql-cursors-hold-no-state.md) | SQL cursors hold no state on the node | Accepted |
| [0126](0126-the-query-settings-route-reads-the-switches-and-writes-the-cluster-settings.md) | The query settings route reads the switches and writes the cluster settings | Accepted |
| [0127](0127-byte-knn-vectors-are-stored-as-lucene-byte-vectors.md) | Byte k-NN vectors are stored as Lucene byte vectors | Accepted |
| [0128](0128-field-aliases-resolve-at-the-query-builder.md) | Field aliases resolve at the query builder and refuse elsewhere | Accepted |
| [0129](0129-built-in-analyzers-ride-the-field-analyzer-name.md) | Built-in analyzers ride the field's analyzer name | Accepted |
| [0130](0130-ltr-features-are-a-third-document-set.md) | LTR features are a third document set | Accepted |
| [0132](0132-new-ordinary-indexes-record-stock-routing-shards.md) | New ordinary indexes record stock routing shards | Accepted |
| [0133](0133-zstd-stored-fields-follow-the-index-codec.md) | Zstd stored fields follow the index codec | Accepted |
| [0134](0134-index-gc-deletes-controls-writer-version-retention.md) | Index gc_deletes controls writer version retention | Accepted |
| [0135](0135-explicit-native-ann-formats.md) | Expose explicit native ANN methods | Proposed |
| [0150](0150-authorization-by-resolved-names-and-per-item-checks.md) | Authorization by resolved names, per-item checks and ids in use | Accepted |
| [0180](0180-dashboards-tenants-are-isolated-by-a-request-namespace.md) | Dashboards tenants are isolated by a request namespace | Accepted |
| [0140](0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md) | A trusted proxy proves itself over the edge channel, never by its address | Accepted |
| [0141](0141-jwt-header-url-parameter-several-keys-and-optional-exp.md) | The JWT domain reads stock's header and URL parameter, holds several keys, and may accept a token without `exp` | Accepted |
| [0142](0142-ldap-starttls-failover-nested-groups-and-attribute-roles.md) | LDAP logins gain StartTLS, several hosts, nested groups and attribute roles | Accepted |
| [0143](0143-ldap-gives-roles-to-users-of-other-domains.md) | LDAP gives backend roles to users that other domains authenticated | Accepted |
| [0144](0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md) | A client certificate can name its user by the whole subject DN | Accepted |
| [0145](0145-certificate-info-reload-and-upgrade-check.md) | Certificate info, certificate reload and the configuration upgrade check | Accepted |
| [0146](0146-saml-assertions-are-exchanged-for-a-token.md) | SAML assertions are exchanged for a token, checked by a strict in-tree verifier | Accepted |
| [0170](0170-stored-security-config-and-persisted-security-settings.md) | Stored `securityconfig` in a sixth set, `plugins.security.*` in the cluster register | Accepted |
| [0171](0171-audit-parity-stored-config-and-bounded-sinks.md) | Stored audit configuration, bounded index and webhook sinks | Accepted |
| [0172](0172-on-behalf-of-and-api-tokens.md) | Stateless on-behalf-of tokens, API tokens as documents in the settings set | Accepted |
| [0190](0190-sharded-security-directory-sets.md) | Internal users and tenants are sharded directory sets, looked up by name | Accepted |
| [0191](0191-operational-settings-are-persisted-not-env.md) | Operational settings are persisted settings, not environment variables | Accepted |
| [0192](0192-kerberos-by-a-native-ticket-acceptor.md) | Kerberos (SPNEGO) by a native ticket acceptor, without GSSAPI | Accepted |
| [0193](0193-compliance-history-per-document-at-the-node-render-seams.md) | Compliance read and write history, per document, raised at the node's render seams | Accepted |
| [0194](0194-stock-faiss-hnsw-mappings-are-admitted-by-a-setting.md) | Stock faiss hnsw mappings are admitted, behind a persisted setting | Accepted |
| [0195](0195-knn-mode-and-compression-level-are-accepted-at-full-precision.md) | k-NN mode and compression_level are accepted and served at full precision | Accepted |
| [0196](0196-knn-quantization-is-not-built-until-a-measured-need.md) | k-NN quantization is not built until a measured need | Accepted |
| [0197](0197-infrastructure-seams-are-in-process-providers-and-the-plugin-system-is-for-external-code.md) | Infrastructure seams are in-process providers chosen by name; the plugin system is for external code | Accepted |
| [0199](0199-a-write-to-a-missing-index-makes-it-by-default.md) | A write to a missing index makes it, as stock does, bounded per request | Accepted |
| [0198](0198-an-external-authenticator-is-an-authenticate-plugin-point-and-a-token-domain.md) | An external authenticator is an `authenticate` plugin point served as a token domain | Proposed |
| [0199](0199-context-aware-segments-flush-per-partition-in-the-plain-writer.md) | Context-aware segments flush per partition in the plain writer | Accepted |
| [0200](0200-wildcard-field-is-a-trigram-doc-values-format-behind-a-node-setting.md) | The wildcard field is a trigram doc-values format behind a node setting | Accepted |
| [0203](0203-a-wildcard-field-document-holds-several-values-joined-by-a-byte-text-never-holds.md) | A wildcard field document holds several values, joined by a byte text never holds | Accepted |
| [0204](0204-a-wildcard-index-is-rust-only-and-a-java-node-fails-closed.md) | A wildcard index is Rust-only, and a Java node fails closed | Accepted |
| [0205](0205-a-held-shard-rechecks-its-descriptor-so-a-read-block-takes-effect.md) | A held shard rechecks its descriptor, so a read block takes effect | Accepted |
| [0206](0206-a-node-keeps-its-slowest-recent-searches-in-bounded-windows.md) | A node keeps its slowest recent searches in bounded windows | Accepted |
| [0207](0207-cluster-wide-top-queries-ask-each-node-once-on-demand.md) | Cluster-wide top queries ask each node once, on demand | Accepted |
| [0212](0212-the-engine-looks-at-a-searchs-limits-inside-a-shard.md) | The engine looks at a search's limits inside a shard | Accepted |
| [0213](0213-live-branch-catalog.md) | Live branches from a persistent object index | Proposed |
| [0214](0214-disposable-shard-checkpoints.md) | Retire disposable shard checkpoints before term sweeps reclaim their files | Proposed |
| [0215](0215-writable-branches-over-sealed-prefixes.md) | Writable branches over sealed prefixes | Proposed |
| [0216](0216-detached-branch-security.md) | Detached branch security | Accepted |
| [0217](0217-node-settings-read-like-stock-opensearch.md) | Node settings are read like stock OpenSearch reads `opensearch.yml` | Accepted |
| [0218](0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) | A Rust node joins a stock OpenSearch cluster through composed planes, then hosts serverless and EBS indices in it | Accepted |
| [0219](0219-writer-shards-charged-to-a-pool-of-their-own.md) | A writer's open shards are counted in a pool of their own, and reserved before a stock member opens one | Accepted |
| [0220](0220-an-index-moves-into-another-online-whole-or-by-query.md) | An index moves into another online, whole or by a query, with no Java plugin | Accepted |
| [0225](0225-a-rust-node-stands-for-stock-cluster-manager.md) | A Rust node stands for stock cluster manager: crate `oss-stock-manager` (layer 4), a local persisted state, a caretaker that wins and abdicates before a full leader | Accepted |
| [0226](0226-rust-1-101-and-sccache-for-builds.md) | Rust 1.101.0, and sccache for CI (Actions cache, only main writes) and local builds (bootstrap.sh sets the user's rustc wrapper) | Accepted |
| [0227](0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md) | A Rust node leads a stock cluster only when no Java node can: `oss-stock-leader` (layer 5), `oss-stock-allocation` (layer 3) in a parallel track, manager to layer 4 | Accepted |
| [0900](0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) | EBS mode: block volumes as the durable tier, with pluggable state, shard copy and log durability | Accepted (feature/ebs-mode) |
| [0901](0901-quorum-write-log-for-ebs-indices.md) | The quorum write log for EBS indices | Accepted (feature/ebs-mode) |
| [0902](0902-the-state-role-is-a-raft-group-of-registers.md) | The state role is a Raft group of registers, hand-written sans-IO and held to a simulation | Accepted (feature/ebs-mode) |
| [0903](0903-the-state-role-persists-a-wal-and-snapshots.md) | The state role keeps registers in memory, behind a write-ahead log and snapshots | Accepted (feature/ebs-mode) |
| [0904](0904-the-state-role-speaks-over-the-transport.md) | The state role speaks over the transport: opaque actions, a driver thread, a deadline-bound client | Accepted (feature/ebs-mode) |
| [0905](0905-the-state-group-changes-its-members-one-server-at-a-time.md) | The state group changes its members one server at a time: config entries, learners, no reused ids | Accepted (feature/ebs-mode) |
| [0906](0906-the-state-role-splits-its-keys-into-ranges.md) | The state role splits its keys into ordered ranges, one Raft group each: bounds in the log, split by freeze, local cut, root create as the commit point | Accepted (feature/ebs-mode) |
| [0907](0907-commit-manifests-name-the-holders-that-confirmed-them.md) | Commit manifests name, in an optional `holders` field (at most 8), the holders the copy gate confirmed before the swap; readers of shards on node disks ask them first | Accepted (feature/ebs-mode) |
| [0908](0908-ebs-metadata-and-membership-without-the-object-store.md) | EBS mode can keep index metadata, shard heads, commit registers and leases on the `state` role (`serverless.state.metadata.backend: group`), not in a system index or the bucket; discovery adds a `seeds` provider with peer pull; mixed backends refused | Accepted (feature/ebs-mode) |
| [0909](0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md) | State data groups sit on a subset of a pool of state nodes (register `members/pool`, rendezvous target with zones, swap moves); idle groups quiesce (`serverless.state.quiesce_ticks`, default 30 ticks since 2026-12-19) | Accepted (feature/ebs-mode) |
| [0910](0910-the-state-role-backs-up-its-groups-to-an-object-store.md) | The root group's leader backs every state group up to an object store as a set of snapshot files that tile the key space; a voter's first boot restores a named set with index, term and generations raised past the lost cluster | Accepted (feature/ebs-mode) |
