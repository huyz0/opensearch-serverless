# Port a stock plugin

Start from what the stock plugin implements, not from its name. For each interface below, the answer is one of: a plugin **point** (external code, [contract](../plugin/contract.md)), an in-process **provider** ([providers](../providers.md)), a **feature port** wired directly in Rust (LTR, k-NN, alerting, ISM and the others in [ADR 0075](../adr/0075-alerting-is-ported-natively.md) and its siblings), or **no equivalent**, with the reason. [ADR 0197](../adr/0197-infrastructure-seams-are-in-process-providers-and-the-plugin-system-is-for-external-code.md) holds the rule behind the rows: a seam on the fencing, bill or acknowledgement path is a provider and never a plugin; a plugin is for external code.

| Stock interface | Here | Why |
|---|---|---|
| `ActionPlugin` (REST handlers, transport actions) | `rest` point | The one point that serves routes. A plugin names its routes in the manifest; a route the node already serves is refused at load. Transport actions have no equivalent: nodes do not call each other through plugins |
| `AnalysisPlugin` (analyzers, tokenizers, filters) | `analyzer` point, pinned per index | Pure and replayable, so an index pins `{module, point, version, sha256}` and a node without the module refuses the index |
| `IngestPlugin` (processors) | `ingest` point: **reserved, refused at load** | No dispatcher yet. Built-in processors are in the node; the point arrives with its first consumer |
| `SearchPlugin` (queries, aggregations, rescorers, suggesters, score functions) | `query`, `agg`, `pipeline_agg` points: **reserved, refused at load**; rescore and suggest are not points | Nothing dispatches them. A query type a plugin needs is a feature port in the reader until a point exists |
| `ScriptPlugin` (script engines) | `script` point: **reserved**; Painless is not ported | A script engine is a feature port ([compatibility](../compatibility.md)) |
| `MapperPlugin` (field types) | none yet: a manifest `mappings` key is deferred | A field type changes what a segment stores, so it needs a format decision, not a hook |
| `RepositoryPlugin` (snapshot repository types) | provider, not a plugin | Repositories ride the blob store, which is the bill. `fs` and `s3` are built in; a type is chosen per repository by the request, not by a deployment setting, so it is not a `Seam` today |
| `DiscoveryPlugin` (seed hosts, node discovery) | `membership` provider seam, plus the `membership` point for a site-specific source | A hint source only; the lease decides liveness. Built in: `s3-lease`, `kubernetes`; `plugin:<id>` serves a loaded plugin |
| `PersistentTaskPlugin`, job scheduler and `JobSchedulerExtension` | `job_run` point | The node owns the schedule and the lease; the plugin runs one job and returns |
| `Plugin.createComponents`, lifecycle of a plugin | `lifecycle` point | Events delivered as bytes, ceiling 0 |
| `EnginePlugin`, `IndexStorePlugin`, `ShardStoreFactory` | no equivalent | Storage is the object store and one write log per node; an engine swap would change the fencing argument |
| `ClusterPlugin` (allocation deciders, shard routing) | no equivalent | Placement is the node's own, driven by leases and settings |
| `NetworkPlugin`, `SecureSettingsFactory`, transport filters | no equivalent | Transport and TLS are the edge's; authenticators are providers in the security argument and need their own ADR before any becomes a point |
| `SystemIndexPlugin` | no equivalent | Plugin state lives in the plugin's own indices through the doc sink (`index.write` capability) |
| `ExtensiblePlugin`, plugin-to-plugin loading | no equivalent | A plugin never calls another |

## Steps

1. List the interfaces the stock plugin implements and read off the rows above. A row that says provider or feature port is not a plugin: add it to the node (see [add a setting](add-a-setting.md), [add a REST endpoint](add-a-rest-endpoint.md), [providers](../providers.md)).
2. For the rest, pick the tier. **Native** is a signed C-ABI library the operator vets (fastest, in process); **WASM** is sandboxed and metered by fuel; **gRPC** is a separate process over TCP with mutual TLS. [Build and load a native Rust plugin](../../plugins/preferences/README.md) walks one end to end.
3. Write the manifest: the points it serves, the capabilities it needs (`state.read`, `state.write`, `search`, `index.write`, `job`, `egress:<host>`, `identity`, `meta.topics`, `schedule`, `log`; `metrics` is refused until it exists) and its memory. A point that is reserved or a capability that is not implemented is refused at load, and the status route says which.
4. Settings of the plugin are `serverless.<plugin>.*` cluster settings, not environment variables ([principles](../principles.md#settings)). The plugin policy and trust (signatures, hashes, the Extensions pool) are node configuration, read before the cluster state.
5. Run the conformance suite shape: the same calls must give the same bytes or the same failure on every tier (`crates/node/tests/it/plugin_conformance.rs`), and a hostile input must end in the tier's typed status (`plugin_hostile.rs`).

## What stays behind

A stock plugin that mixes interfaces (most do: REST plus a job plus an engine hook) is split by row, so the part with no equivalent is named in the port's notes with the row's reason, and the compatibility report counts it as a gap, not as done.
