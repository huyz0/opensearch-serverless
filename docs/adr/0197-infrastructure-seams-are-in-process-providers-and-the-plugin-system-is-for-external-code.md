# 0197: Infrastructure seams are in-process providers chosen by name; the plugin system is for external code

**Status:** Accepted, 2026-12-08, after two independent reviews. Both asked for changes and agreed on every one; no tie-break was needed. The text below includes them (see "Changes after review").

## Context

Huy asked (2026-12-08) whether built-in infrastructure such as node discovery is worth routing through the plugin system, because deployments need different implementations, and whether some existing providers would be better served as plugins. A comparison of [ADR 0080](0080-one-plugin-system-three-tiers.md) with stock OpenSearch (project file `plugin-evolution/stock-comparison-2026-12-08.md`) found:

- Only `rest`, `lifecycle`, `job_run` and `membership` are dispatched by the node, plus `analyzer` through the index pin. `ingest`, `query`, `pipeline_agg`, `script` and `agg` pass manifest validation and have no caller.
- The thirteen ported plugins (LTR, k-NN, alerting, ISM, AD, ML, SQL and others) are wired by hand. `plugins/builtin.rs` only feeds the status list, `_cat/plugins` and id reservation. ADR 0080 section 9 says they could move onto the system; the code and two earlier double reviews (2026-12-04) say the glue is 30 to 120 lines each and not worth moving.
- Seams for swappable infrastructure already exist or are being built, each in its own shape: `MembershipProvider` with `by_name` and a name list (ADR 0105), the `BlobStore` trait with `OSS_STORE` choosing `fs` or `s3` in an enum, snapshot repository types matched by string, notification channel types matched by string, and on `feature/ebs-mode` the `StateStore`, `ShardCopier` and `LogDurability` plugs of ADR 0900. Each re-invents selection, validation of the name, the error text and the status line.

Forces: the S3-request, bounded-memory and scalability rules; a hot or critical path must not cross an ABI that copies bytes and adds failure modes; the settings rule ([ADR 0191](0191-operational-settings-are-persisted-not-env.md)); plugins stay on by default.

## Decision

### 1. One provider registry, in process

A **seam** is a Rust trait for something that differs by deployment. A **provider** is an implementation in this repository, selected by name. A seam is declared once, as a value:

```
Seam<T: ?Sized> { id, setting_key, scope, default, providers: &[(name, constructor)] }
```

- `id` is a stable name (`blob_store`, `membership`, `state_store`, ...). `setting_key` is the persisted or bootstrap key that names the provider.
- **Selection is a persisted setting wherever the seam runs after the cluster register can be read** (Huy, 2026-12-08: persisted settings, not the operating system's environment). Membership is one: `serverless.membership.provider` and its keys are cluster settings read at start (moved in this ADR's slice, with the registry's fallback: a register value that would refuse the node's start, such as an unknown provider or a service name that is not a DNS label, is answered by the default with a warning, so a bad write cannot crash-loop a node; a deployment that set only the old variable falls back to the leases and the warning names the setting). The environment is used only for a seam that must be built before the register can be read, because the register is stored in the thing it selects: today only the blob store (`OSS_STORE` and the endpoint and credentials), and later the state store and the log durability of ADR 0900. Each such seam says so in `docs/providers.md` (created with the registry slice). Addresses and files that decide where a credential is sent (the Kubernetes API address and token file) stay in the environment, so a settings write cannot redirect them.
- `scope` is `Bootstrap` or `Cluster-at-start`. `Bootstrap` is for the seams just named: the name comes from node-local bootstrap configuration read before the cluster state exists (ADR 0191's bootstrap exception). `Cluster-at-start` reads a persisted cluster setting once when the node starts. Nodes may disagree between a settings change and their next restart; the status table the registry publishes shows which provider each node runs, and a rolling restart is how a change lands, as for every start-only setting. Neither scope switches a provider while the node runs: a swap is a rolling restart.
- The constructor's context carries the bootstrap environment values the seam names (for the blob store, the `OSS_S3_*` values), a settings snapshot where the cluster state is already read, meters and pools.
- The table is not only static: a provider may also be found by **prefix or by runtime registration**, because membership resolves `plugin:<id>` and `kubernetes` beside `by_name` (`boot/provider.rs`). A plugin adapter registers its name at assembly, after the plugins load, before the seam is resolved.
- A constructor takes the seam's context (settings snapshot, meters, pools) and returns `Arc<T>` or a typed refusal naming the provider and the reason. An unknown name is refused at boot with the list of valid names, as `PROVIDER_NAMES` does today for membership. A provider that cannot be built never falls back silently, except where the seam's own ADR says so (membership falls back to lease reads, ADR 0105).
- The registry type is built **with its first two consumers, membership and the blob store, in one slice**, not ahead of them (both reviews). Until the second real seam needs it, a seam keeps its own name list. It lives in `oss-types` (no I/O, no new dependency). Each crate declares its own seam beside its trait, so the dependency direction is unchanged; `oss-node` assembles them and publishes the table (seam, setting, scope, selected provider, valid names) on the plugin status route and in `_cat/plugins`-style output so a rollout where nodes differ is visible.
- Providers are built in, behind Cargo features where they pull a dependency. An external provider is an adapter that registers under a name when a plugin of the right point is loaded (membership already does this, `boot/provider.rs`). The adapter is the only place that crosses the plugin boundary; the trait's callers cannot tell.
- Settings: every new key is registered per [add a setting](../how-to/add-a-setting.md). Bootstrap-scope keys are env or node config by ADR 0191's bootstrap exception. No provider-specific operational knob is an env variable.

Cost: zero requests at runtime (selection is at start); no per-call indirection beyond the `dyn` the traits already use.

### 2. Which seams are providers, which are plugins

Rule used for every row: **a seam inside the fencing, bill or acknowledgement argument is an in-process provider and never a plugin, whatever the call cost. A seam off those paths may be served by a plugin through an adapter once a consumer asks.** The rule rests on trust and on frozen interfaces, not on call cost (section 3 is about cost, and its fixes are not built yet). Nothing here moves a feature port.

| Seam | Today | Verdict | Why |
|---|---|---|---|
| Blob store (`BlobStore`: fs, s3 and S3-compatible) | enum in boot config | **Provider** (bootstrap) | Every byte and request of the system passes it, metered per attempt: it is the bill. Its trait already shapes calls as borrowed key, caller buffer and a sink, so a stable-vtable export is possible later (section 3a). Other object stores (GCS, Azure) arrive as built-in providers behind features |
| State store (`StateStore`, ADR 0900) | EBS branch | **Provider** (bootstrap) | Linearizable registers under every fence. A plugin here puts foreign code inside the fencing argument, and freezes a trait that is still changing |
| Shard copier (`ShardCopier`) | EBS branch | **Provider** (bootstrap) | Not on the fence, bill or ack path by the rule above, so a plugin is allowed in principle; it moves gigabytes through the node's disk and network, so it stays built in until a second implementation is wanted |
| Log durability (`LogDurability`) | EBS branch | **Provider** (bootstrap) | The write acknowledgement path |
| Membership / discovery | `MembershipProvider`, plugin point `membership` | **Provider, plus the existing plugin adapter** | Hint source polled every 2 s on its own thread, never the liveness truth. Kubernetes, EC2, static list and s3-lease are built in. A site-specific one (Consul, a CMDB) is a plugin through the point that already exists |
| Snapshot repository type (fs, s3, url) | string match in the coordinator | **Provider** | Rides the blob store; stock names it `RepositoryPlugin`, we keep the names and add providers, not plugins |
| Audit sink (internal index, webhook, file, log) | modules in `security_audit` | **Deferred: no seam yet** | Off the request path behind a bounded queue (ADR 0098), so a gRPC sink would be safe. No second implementation is asked for; the seam is declared when one is |
| Notification channel (slack, chime, webhook, email, sns, teams) | string match in `notifications_route` | **Deferred: no seam yet** | Low-rate, effectful, egress-only: the best plugin fit in the list. Stock-named channels stay built in for compatibility |
| Authenticators (basic, JWT, SAML, OIDC, LDAP, Kerberos) | `security_auth*` | **Provider** | Per-request, fail-closed, in the security argument. A plugin authenticator needs the request-filter point (P11) and its own ADR |
| ML remote-model connectors | `crates/ml/connector` | **Plugin candidate (gRPC), no consumer** | Connectors live in `lucene-ml`, in tree, today (ml-commons spec). Credentials staying in a plugin process is the reason to revisit; not before a consumer asks |
| Ingest processors needing a model or an external service | none | **Plugin (`ingest` point)** | See section 4 |
| Analyzers | pinned `analyzer` point | **Plugin (unchanged)** | Pure, replayable, pinned per index |
| Placement weights, hint relay, cost meters, edge TLS reload | built in | **Not a seam** | One implementation, no deployment difference; adding a seam adds a name to validate and nothing else |

### 3. What a native plugin call costs today, measured

Huy asked (2026-12-08) for a trusted in-process mode with almost no overhead, as stock Java in-process plugins have, and for the cost of the current native tier against a direct trait call. Measured on the 4-core sandbox, release build, the `sdk-echo` library (project file `plugin-evolution/native-call-overhead-bench-2026-12-08.rs`). **Provisional: emulator sandbox, not a quiet box; read the ratios, not the nanoseconds.**

| Call, 64-byte payload, echo | per call |
|---|---|
| A. borrowed slice through `dyn` trait, no allocation | 3 ns |
| B. `NativeInstance::call` linked in (owned `Vec` back) | 25 ns |
| C. the same through `Guard` (mutex, breaker, tenant map, `catch_unwind`) | 370 ns |
| D. dlopen'd library through `LoadedLibrary::call` | **347,000 ns** |
| E. D through `Guard` | 343,000 ns |
| F. the same C ABI function called on the caller's thread into a reused buffer (scratch experiment, not in the tree) | **47 ns** |
| G. an `abi_stable` vtable call into a dlopen'd library, borrowed slice in and out (scratch crate) | 2.4 ns (direct `dyn`: 1.4 ns), flat from 64 B to 1 MiB |

Where D's 347 µs goes (same run): `LoadedLibrary::call_host` starts **a thread per call** (`bridge::run_bounded`, about 47 µs here) so it can answer 504 at the deadline and serve host requests from the caller, and it allocates **a zero-filled output buffer of `max_out`** (4 MiB for a `rest` route unless the manifest lowers it: about 173 µs here for the map, fault and unmap; a route at 64 KiB costs 1.5 µs). A 4 KiB payload at 64 KiB `max_out` measured 62 µs, the thread. D at 1 MiB is 590 µs against F's 106 µs, whose two copies are the SDK's own. So:

- **The C ABI is not the cost.** Row F is a single indirect call with borrowed in and out; row G, a typed stable vtable, is the same 2 to 3 ns. A stable-vtable mode would not be faster than the C ABI call the tier already makes.
- **The host wrapper is the cost**, about 7,000 times the call, and it is fixable inside ADR 0080 with no ABI change (section 3a, steps 1 and 2).
- At 10,000 calls a second the wrapper burns roughly 3 to 4 cores; one call is 0.35 ms against a REST request of a few ms, so a `rest` plugin did not notice it, and a per-block, per-query or provider call would.

### 3a. A trusted fast path for native plugins, and the stable-vtable question

Two steps, in this order, each measured before and after:

1. **Do not zero a `max_out` buffer per call.** Take the response buffer from a pool sized to the route's ceiling, and let a plugin that knows its length ask for the exact buffer through an additive host function (`out_reserve_v1`, a minor ABI bump), as the host already offers `alloc`. The 4 MiB default for `rest` drops to the 64 KiB default planned in PLAN P2a. Expected: 173 µs to under 2 µs.
2. **Cut the thread, in two stages, only after step 1 is measured.**
   - *2a, reused worker.* A plugin keeps a small pool of persistent worker threads (at most its bulkhead of 8). The caller hands the call over and waits for the answer with the deadline, exactly as now, so the 504 at the deadline, the `serial` gate release and the host-request channel are unchanged. Expected 5 to 10 µs a call instead of 47 µs plus spawn. This needs no new safety argument.
   - *2b, true inline*, only if 2a's number is still too high for a named caller. It is **refused for `serial` libraries** (the gate would stay held by the stuck call and every waiter would pile up behind it, past the bulkhead), allowed only for `rest` and `analyzer` calls made on a disposable worker thread (never for `membership`, `job_run` or `lifecycle`, whose callers are node-owned threads), must keep the `catch_unwind` fence, and needs the watchdog. **That watchdog does not exist today**: ADR 0080 section 1a describes one, but the code's only deadline is the caller's `recv_timeout` in `run_bounded`. 2b therefore builds it (a thread started by the first in-flight call, waiting on a condition variable for the earliest deadline, a slot array written with two atomic stores per call), passes `plugin_hostile.rs` unchanged, and states how a host request from a thread the plugin started is answered (today it fails `Unavailable`; the answer stays that). The cost of 2b is the loss of the 504 at the deadline: the caller's thread is lost with the stuck call, bounded by the bulkhead and by quarantine.
3. **Trim the `Guard`** (row C, 370 ns): no per-call `String` for the tenant counter (a fixed-size table keyed by the tenant hash, bounded as the breaker table already is), the breaker check on an atomic state word, the mutex only on state changes. Expected: under 100 ns. This applies to every tier.

After steps 1 and 3 and stage 2a the call is expected to cost single-digit microseconds, and after 2b a few tens of nanoseconds over a trait call plus the plugin's own copies, which is the order of a stock Java plugin call. These are targets, not results: rows F and G are scratch experiments, so each stage is measured in the tree with the benchmark before it is kept. 2b costs what stock Java also pays: the plugin runs on the node's own threads and a plugin that loops forever costs workers until the watchdog quarantines it.

**Is `abi_stable` or `stabby` worth adding?** Not for speed (row G equals row F). They give typed, layout-checked trait objects (`RSlice`, `RString`, `RResult`, a checked root module) and a load-time check that two sides agree on every type's layout, instead of our hand-versioned `repr(C)` structs. They cost a dependency inside the frozen contract (every plugin pins one version of the crate; neither is maintained at the pace of the compiler), still need `unsafe` in the loader, still cannot unload, and are Rust-only, so the gRPC and WASM tiers get nothing from them. Decision: **not adopted for the point ABI.** Revisit for a **seam trait exported by a third party** (a `BlobStore` or `MembershipProvider` implemented outside this repository): there the typed vtable saves hand-writing a C struct per method. If that day comes, the seam trait is frozen as a versioned interface (`BlobStore_v1`), which is a larger commitment than the call cost, so it needs its own ADR and a second implementer asking for it. Until then seam traits stay ordinary Rust, shaped as borrowed key, caller buffer and sink (the `BlobStore` already is), so the door stays open.

Other mechanisms and why not: a raw `cdylib` exchanging Rust types is unsound (no stable Rust ABI); WASM components with WIT give typed sandboxed interfaces and are the right home for a WIT description of the points (cleanup 7) but are the slower, isolated tier by design; stdio JSON-RPC and Cap'n Proto are gRPC with other framing; embedded interpreters (Rhai, `mlua`, QuickJS) serve scripts, and Painless is built in; `inventory` or `linkme` static registration is what the registry of section 1 is.

### 4. Cleanups to ADR 0080 and the plugin system

1. **Amend ADR 0080 section 9:** the plugin system is for external plugins and for the points that are live. Built-in ports stay wired directly and are not required to implement `NativeInstance`. `builtin.rs` keeps its status and id-reservation role.
2. **Refuse a manifest that names a `reserved` point** (no dispatcher) at load, naming the point. No escape hatch: a point is activated by its own spec and catalogue change.
3. **`ingest`: stays deferred** (both reviews). `ingest` is `Reserved` with no caller, and the one candidate, text embedding for hybrid search, runs inside the ML plugin in tree. The trigger stays written in `docs/plugin/contract.md`: a named consumer and the two-phase bulk design.
4. **`rescore` and a manifest `mappings` key:** deferred with their triggers, recorded in `docs/plugin/contract.md`.
5. **Extensions pool:** when `OSS_EXTENSIONS_PERCENT` is unset or 0 and the policy holds a WASM or gRPC plugin, the boot message names the percent the policy needs and says the plugin did not load. Auto-sizing needs an amendment of ADR 0004 and 0052 and waits.
6. **Host calls:** implement `log` and `identity` in the production host for the tiers that may use them. **Drop `metrics` from the grant list** until a plugin needs it; when it does, plugin-labelled counters are bounded per plugin so a plugin cannot create unbounded label cardinality.
7. **How-to "port a stock plugin":** maps each stock interface to a point, a provider seam or "no equivalent, and why". The WIT file and the `plugin check` command are dropped from this ADR: nothing uses them yet.

### 5. Order of work

Each slice has its own spec only where it changes behaviour.

1. Cleanups 2, 5, 6 and the ADR 0080 amendment (cleanup 1) with the deferral notes (3, 4). Cheap, and they remove a way to load a plugin that never runs.
2. **Native call path** (section 3a steps 1 and 3, then 2a): pooled response buffer from the Extensions pool with an `// ALLOC:` bound and a pool size cap, trimmed breaker and tenant guard (the breaker guard in `ext/native.rs`, not the crash-loop file guard in `ext-native/guard.rs`), reused workers. Own spec. Measured before and after with the benchmark in project files; the hostile soak and the conformance suite run unchanged. 2b only on a named caller.
3. **Provider registry with membership and the blob store** in one slice: `oss-types` module, the check that every declared seam has its bootstrap key documented in `docs/providers.md`, a planted violation in `scripts/selftest-checks.py` and a row in `docs/mechanical-gates.md`. Behaviour and request counts unchanged.
4. Snapshot repository types onto the registry.
5. `StateStore`, `ShardCopier` and `LogDurability` declare their seams when `feature/ebs-mode` reaches `main`; the EBS thread owns those files and is told, not edited.
6. The how-to (cleanup 7).

## Consequences

- **Easier:** one way to add a deployment variant (a trait, a provider, a name); one status table; one error for a wrong name; deployments differ by bootstrap configuration, not by a fork.
- **Easier to reason about:** no foreign code in the fencing, the bill path or the ack path.
- **Harder:** a site-specific blob store or state store cannot be dropped in without a release. That is deliberate: it is how the S3-request and fencing rules stay checkable.
- **Rules out:** providers swapped while the node runs; plugin-provided blob, state, copy and log providers.
- **Requests and CPU:** none added. Selection runs once at start.

## Changes after review (2026-12-08)

Two independent reviewers, given the ADR and the code and not the author's conclusions, both found: the inline call as first written is unsound for `serial` libraries and for node-owned caller threads, the section 1a watchdog does not exist in the code, and the 504 at the deadline is lost with it; the registry should not be built ahead of its second consumer; `Cluster` scope has no definition; `ingest` should stay deferred; notification and audit seams have no consumer; `ShardCopier` contradicted the scope rule. Reviewer A also asked to refuse reserved points with no escape hatch, drop `metrics` from the grants and drop the WIT file. Reviewer B did not object to those three. All are in the text above. The reviewers agreed on the three required changes of each, so no tie-break ran. Both confirmed the cost finding (a thread and a zeroed `max_out` buffer per call) against the code and that the C ABI itself is not the cost. Neither could verify rows F and G, which are scratch experiments: the text calls them targets.

## Changes after build (2026-12-08)

The registry landed with membership and the blob store. Snapshot repository types (slice 4) did not move onto it: a repository's type is chosen by each repository's own `PUT`, not by one setting a node reads at start, and its three call sites (the settings check in the coordinator, the export and the restore in the node) take different contexts. A `Seam` selects by setting at start, so it does not fit; a name-to-constructor table without a setting would, and is built when a third repository type is wanted. Authenticators need their own ADR for a request-filter point first, and `StateStore`, `ShardCopier` and `LogDurability` declare their seams when the EBS branch reaches `main`. The guard trim of section 3a was dropped: measured, the breaker and tenant guard cost about 3 us a call.

## Alternatives rejected

- **Move the built-in ports onto the plugin system** (ADR 0080 section 9 as written): 30 to 120 lines of glue per port saved, at the price of a codec on in-process calls or a second fast path that must also skip the breaker and the guard. Rejected twice on 2026-12-04.
- **Every seam as a plugin point:** an ABI on the bill, fence and ack paths.
- **Environment-variable selection per seam:** contradicts ADR 0191 for everything that is not bootstrap.
- **A dynamic provider switch:** a store or state swap under a running node breaks the fencing argument; deferred to a seam's own ADR.
