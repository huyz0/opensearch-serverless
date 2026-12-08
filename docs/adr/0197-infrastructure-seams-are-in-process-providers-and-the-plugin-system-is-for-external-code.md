# 0197: Infrastructure seams are in-process providers chosen by name; the plugin system is for external code

**Status:** Proposed. Needs two independent reviews (and a tie-break if they disagree) before it is accepted.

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
- `scope` is `Bootstrap` (read from node-local bootstrap configuration before the cluster state exists, as `OSS_STORE` is today) or `Cluster` (a persisted cluster setting read when the node starts). Neither scope switches a provider while the node runs: a provider swap is a rolling restart. `Dynamic` is not offered; a seam that later needs it adds it by its own ADR.
- A constructor takes the seam's context (settings snapshot, meters, pools) and returns `Arc<T>` or a typed refusal naming the provider and the reason. An unknown name is refused at boot with the list of valid names, as `PROVIDER_NAMES` does today for membership. A provider that cannot be built never falls back silently, except where the seam's own ADR says so (membership falls back to lease reads, ADR 0105).
- The registry type lives in `oss-types` (no I/O, no new dependency). Each crate declares its own seam beside its trait, so the dependency direction is unchanged; `oss-node` assembles them and publishes the table (seam, setting, scope, selected provider, valid names) on the plugin status route and in `_cat/plugins`-style output so a rollout where nodes differ is visible.
- Providers are built in, behind Cargo features where they pull a dependency. An external provider is an adapter that registers under a name when a plugin of the right point is loaded (membership already does this, `boot/provider.rs`). The adapter is the only place that crosses the plugin boundary; the trait's callers cannot tell.
- Settings: every new key is registered per [add a setting](../how-to/add-a-setting.md). Bootstrap-scope keys are env or node config by ADR 0191's bootstrap exception. No provider-specific operational knob is an env variable.

Cost: zero requests at runtime (selection is at start); no per-call indirection beyond the `dyn` the traits already use.

### 2. Which seams are providers, which are plugins

Rule used for every row: **a seam inside the fencing, bill or acknowledgement argument is an in-process provider and never a plugin, whatever the call cost. A seam that is off those paths, or that needs a foreign language or a trust boundary, may be served by a plugin through an adapter.** The measurements in section 3 show the call cost of a trusted in-process plugin can be made close to a trait call, so cost is no longer the reason; the reasons are trust, frozen interfaces and the argument above. Nothing here moves a feature port.

| Seam | Today | Verdict | Why |
|---|---|---|---|
| Blob store (`BlobStore`: fs, s3 and S3-compatible) | enum in boot config | **Provider** (bootstrap) | Every byte and request of the system passes it, metered per attempt: it is the bill. Its trait already shapes calls as borrowed key, caller buffer and a sink, so a stable-vtable export is possible later (section 3a). Other object stores (GCS, Azure) arrive as built-in providers behind features |
| State store (`StateStore`, ADR 0900) | EBS branch | **Provider** (bootstrap) | Linearizable registers under every fence. A plugin here puts foreign code inside the fencing argument, and freezes a trait that is still changing |
| Shard copier (`ShardCopier`) | EBS branch | **Provider** (bootstrap or cluster) | Gigabytes per call; with a borrowed-buffer shape a vtable could carry it, but it is a bulk path on the node's disk and network, so it stays built in until a second implementation is wanted |
| Log durability (`LogDurability`) | EBS branch | **Provider** (bootstrap) | The write acknowledgement path |
| Membership / discovery | `MembershipProvider`, plugin point `membership` | **Provider, plus the existing plugin adapter** | Hint source polled every 2 s on its own thread, never the liveness truth. Kubernetes, EC2, static list and s3-lease are built in. A site-specific one (Consul, a CMDB) is a plugin through the point that already exists |
| Snapshot repository type (fs, s3, url) | string match in the coordinator | **Provider** | Rides the blob store; stock names it `RepositoryPlugin`, we keep the names and add providers, not plugins |
| Audit sink (internal index, webhook, file, log) | modules in `security_audit` | **Provider, plugin adapter later** | Already off the request path behind a bounded queue (ADR 0098), so a gRPC sink is safe. Needs a named consumer first |
| Notification channel (slack, chime, webhook, email, sns, teams) | string match in `notifications_route` | **Provider; custom channels later as a plugin** | Low-rate, effectful, egress-only: the best plugin fit in the list. Stock-named channels stay built in for compatibility |
| Authenticators (basic, JWT, SAML, OIDC, LDAP, Kerberos) | `security_auth*` | **Provider** | Per-request, fail-closed, in the security argument. A plugin authenticator needs the request-filter point (P11) and its own ADR |
| ML remote-model connectors | `crates/ml/connector` | **Plugin candidate (gRPC)** | Credentials stay in the plugin's process; the ADR 0080 section 9 already names them. Not built until a consumer asks |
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
2. **Run a call on the caller's thread when the plugin is trusted and declares `"calls": "inline"`**, and watch it instead of spawning for it. Host requests from the plugin already arrive through `OssHost.call`, a function pointer; the host answers it on the same thread through a per-thread current-host pointer, so the channel pair and the thread are not needed. The deadline moves to the one watchdog thread the ADR already specifies (section 1a: started by the first in-flight call, waits on a condition variable for the earliest deadline): a call registers `(deadline, plugin)` in a slot array and clears it on return, two atomic stores. A call past its deadline marks the plugin stuck, as now, and `stuck_action` quarantine or exit applies; **what changes is that the caller's own thread is lost with the stuck call instead of being given back with a 504.** The loss is bounded by the bulkhead (8 per plugin) and a stuck plugin is quarantined at once, so at most 8 workers per plugin, once. A plugin that declares a blocking call stays on the thread-per-call path. Expected: row D's 60 µs to about row F plus the guard.
3. **Trim the `Guard`** (row C, 370 ns): no per-call `String` for the tenant counter (a fixed-size table keyed by the tenant hash, bounded as the breaker table already is), the breaker check on an atomic state word, the mutex only on state changes. Expected: under 100 ns. This applies to every tier.

After these, a trusted native call costs a few tens of nanoseconds over a trait call plus the plugin's own copies, which is the order of a stock Java plugin call (a virtual call, no isolation). The price is what stock Java also pays and ADR 0080 section 1a already states: the plugin is in the node's address space and fault domain, now also **on the node's own threads**, and a plugin that loops forever costs workers until the watchdog quarantines it.

**Is `abi_stable` or `stabby` worth adding?** Not for speed (row G equals row F). They give typed, layout-checked trait objects (`RSlice`, `RString`, `RResult`, a checked root module) and a load-time check that two sides agree on every type's layout, instead of our hand-versioned `repr(C)` structs. They cost a dependency inside the frozen contract (every plugin pins one version of the crate; neither is maintained at the pace of the compiler), still need `unsafe` in the loader, still cannot unload, and are Rust-only, so the gRPC and WASM tiers get nothing from them. Decision: **not adopted for the point ABI.** Revisit for a **seam trait exported by a third party** (a `BlobStore` or `MembershipProvider` implemented outside this repository): there the typed vtable saves hand-writing a C struct per method. If that day comes, the seam trait is frozen as a versioned interface (`BlobStore_v1`), which is a larger commitment than the call cost, so it needs its own ADR and a second implementer asking for it. Until then seam traits stay ordinary Rust, shaped as borrowed key, caller buffer and sink (the `BlobStore` already is), so the door stays open.

Other mechanisms and why not: a raw `cdylib` exchanging Rust types is unsound (no stable Rust ABI); WASM components with WIT give typed sandboxed interfaces and are the right home for a WIT description of the points (cleanup 7) but are the slower, isolated tier by design; stdio JSON-RPC and Cap'n Proto are gRPC with other framing; embedded interpreters (Rhai, `mlua`, QuickJS) serve scripts, and Painless is built in; `inventory` or `linkme` static registration is what the registry of section 1 is.

### 4. Cleanups to ADR 0080 and the plugin system

1. **Amend ADR 0080 section 9:** the plugin system is for external plugins (and for the points listed live). Built-in ports stay wired directly; they are not required to implement `NativeInstance`. `builtin.rs` keeps its status and id-reservation role.
2. **Refuse a manifest that names a `reserved` point** (no dispatcher) at load, naming the point, unless the policy entry sets `allow_reserved` for authors testing ahead of a point. Today such a plugin validates and never runs.
3. **`ingest` point:** decided by this ADR's reviews, not by me. Question put to them: is text embedding for the hybrid query (a model call per block, `ingest`, gRPC) a named consumer, and does the bulk path's two-phase need justify the change now? If both say yes, the point is wired by its own spec; otherwise the earlier deferral stands and the trigger stays written down.
4. **`rescore` and a manifest `mappings` key:** stay deferred with their triggers (a plugin that needs them). Recorded in `docs/plugin/contract.md`.
5. **Extensions pool:** when `OSS_EXTENSIONS_PERCENT` is unset and the policy holds a WASM or gRPC plugin, the boot message names the percent the policy needs and says the plugin did not load (P2a). Auto-sizing needs an amendment of ADR 0004 and 0052 (pools come from the page-cache share at boot) and waits.
6. **Host calls `identity`, `log`, `metrics`:** implemented in the production host for the tiers that may use them, or removed from the grant list until they are. One reviewed choice per call, in the slice.
7. **Tooling and docs:** a `plugin check` command (manifest validation without loading), a WIT file describing the points for the WASM tier, and a how-to "port a stock plugin" that maps each stock interface to a point, a provider seam or "no equivalent, and why".

### 5. Order of work

Each slice has its own spec only where it changes behaviour.

0. **Native call path** (section 3a steps 1 to 3): pooled response buffer, inline call with the watchdog slots, trimmed `Guard`. Own spec. Measured before and after with the benchmark in project files, and the hostile soak (`plugin_hostile.rs`) and the conformance suite run unchanged. No manifest key is needed for step 1 and 3; step 2 adds `calls`.
1. `oss-types` provider module (`Seam`, selection, refusal text), a check that every declared seam has a setting key in the registry and a row in `docs/providers.md`, with a planted violation in `scripts/selftest-checks.py` and a row in `docs/mechanical-gates.md`.
2. Move membership onto it (names, status line); the plugin adapter registers by name. Behaviour and request counts unchanged.
3. Blob store and snapshot repository types on it. `OSS_STORE` stays the bootstrap key; the enum becomes a registry lookup.
4. Notification channel and audit sink seams (built-in providers only).
5. Cleanups 2, 5, 6, 7 of section 4; cleanup 1 is this ADR's amendment of 0080.
6. Cleanup 3 only if the reviews say so.
7. `StateStore`, `ShardCopier` and `LogDurability` declare their seams when `feature/ebs-mode` reaches `main`; the EBS thread owns those files and is told, not edited.

## Consequences

- **Easier:** one way to add a deployment variant (a trait, a provider, a name); one status table; one error for a wrong name; deployments differ by bootstrap configuration, not by a fork.
- **Easier to reason about:** no foreign code in the fencing, the bill path or the ack path.
- **Harder:** a site-specific blob store or state store cannot be dropped in without a release. That is deliberate: it is how the S3-request and fencing rules stay checkable.
- **Rules out:** providers swapped while the node runs; plugin-provided blob, state, copy and log providers.
- **Requests and CPU:** none added. Selection runs once at start.

## Alternatives rejected

- **Move the built-in ports onto the plugin system** (ADR 0080 section 9 as written): 30 to 120 lines of glue per port saved, at the price of a codec on in-process calls or a second fast path that must also skip the breaker and the guard. Rejected twice on 2026-12-04.
- **Every seam as a plugin point:** an ABI on the bill, fence and ack paths.
- **Environment-variable selection per seam:** contradicts ADR 0191 for everything that is not bootstrap.
- **A dynamic provider switch:** a store or state swap under a running node breaks the fencing argument; deferred to a seam's own ADR.
