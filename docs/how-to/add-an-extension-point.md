# Add an extension point

Extensions are C modules and WASM modules on an ABI this repository defines, informed by hsearch's extension ABI v1 but not depending on it ([ADR 0002](../adr/0002-runtime-dependencies.md)). Points planned by the assessment: analyzer, query, ingest, scoring, aggregation, filter, rest, job, auth.

Rules for a new point:

- A module receives bytes and returns bytes. It never gets a handle to an index, blob or socket.
- One call carries a block (1,024 docs, 16 documents, one batch), never one value per call.
- Points that build terms (analyzer, ingest) are deterministic and import nothing, so recovery reproduces them.
- An index pins `{module, point, version, sha256}`; a node without the pinned module refuses the index.
- Host calls a module makes are charged to the tenant's request counters, and module limits (fuel, memory, deadline) answer 429 when exceeded, never a silent fallback.

A worked example is the `analyzer` point ([ADR 0053](../adr/0053-the-analyzer-extension-point.md), [spec](../specs/extension-analyzer/SPEC.md)). Its order of work, which a new point follows:

1. The point's codec and a module run as that point (`oss-ext`, `oss-ext-wasm`), with the host refusing malformed output.
2. The index pins the module at create (a setting the coordinator validates, resolves limits for and records), gated by a cluster setting that stays off.
3. Every site that would build the thing a built-in builds takes the module instead or refuses: the writer, replay and takeover, the reader's open and its queries, the overlay, highlighting. A node that cannot run the pin refuses and never falls back.
4. A failed call answers by what a caller can do (429, 502, 400), not a generic 500.
5. The soak, replay equality and measurements are recorded before the setting is turned on anywhere.

## Points served by the plugin system

The plugin registry serves `rest`, `lifecycle`, `job_run` and `membership` under [ADR 0080](../adr/0080-one-plugin-system-three-tiers.md). The [plugin contract](../plugin/contract.md#points) lists the allowed tiers, message bounds and activation for every point. Index-pinned analyzers use the WASM path above.

Add a registry point when a named consumer requires it. Define the name, version, determinism, limits, tiers and activation in the `oss-ext` catalogue. The same codec serves the supported tiers, including a native shared library over the C ABI, a WASM module and a gRPC process through `Call`.

1. Add its catalogue entry and its codec with golden vectors in `oss-ext`, with the tiers allowed to serve it.
2. Call it through the plugin's `Guard` (`oss_ext::native`), so the breaker, the bulkhead of 8 calls and 2 a tenant, the deadline and the `Extensions` pool reservation apply as for every point; never call a plugin directly.
3. Map each failure to what a caller can do (429, 504, 503, 502, 400); 500 is left for a plugin that panicked.
4. Add the point to the conformance suite so every tier it allows gives the same answer for the same bytes.

**Checks:** `scripts/check-extension-pins.py` (no shipped configuration turns analyzer pins on) and `scripts/check-analyzer-sites.py` (a new file that builds a built-in analyzer is reviewed against pins).
