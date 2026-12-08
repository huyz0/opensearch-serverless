# Make the plugin system ready for its first Rust adopter

Keep three deployment tiers and the existing wire formats. Give operators an accurate account of what the host serves, use route registration to record built-in ownership, and make one useful SDK plugin deployable through the normal node configuration.

## Delivery order

1. **Contract and status.** Distinguish points served by the plugin registry, the index-pinned WASM analyzer, and reserved catalogue entries. Report the status of declared points and capabilities without changing manifest admission or the meaning of `state`. Keep the capability policy as the authority for grants.
2. **Built-in route ownership.** Record the owning plugin where routes are mounted. Use that ownership for status, CAT and collisions. Keep a static inventory for stock component names and reserved plugin IDs.
3. **SDK and reference plugin.** Add named point dispatch and typed helpers over the existing REST and state codecs. Ship a caller-scoped preferences example with REST routes and state read/write grants. Deploy it as a native SDK library through `OSS_PLUGINS`, using the same build and policy instructions as an operator.

Add a point only once a consumer and its data contract are known. A batch of feature vectors for an external LTR scorer is a candidate. Ingest needs a consumer that can operate on a bounded document batch.

## Acceptance criteria

- AC-1: The catalogue and public contract identify `rest`, `lifecycle`, `job_run` and `membership` as registry points, `analyzer` as an index-pinned WASM point, and `ingest`, `query`, `pipeline_agg`, `script` and `agg` as reserved. Existing manifest and codec compatibility tests pass.
- AC-2: The status route reports each loaded policy plugin's declared points and whether each granted capability is implemented. `identity`, host-call `log` and host-call `metrics` report unavailable. An empty registry and built-in rows retain their existing fields, and status reads no objects.
- AC-3: A built-in route's declared owner determines its status and CAT counts and appears in collision errors. Gate toggles, aliases, reserved IDs and previously refused policy claims retain their behavior.
- AC-4: The reference plugin uses the Rust SDK and existing ABI, mounts through production boot, stores and reads data through the host, and refuses an undeclared or ungranted operation. A second authenticated caller cannot read the first caller's data. The deployer can reproduce the boot and request sequence from the example instructions.

## Request budget and risks

Status and route ownership remain memory-only. The example does no work at startup or while idle. Each example read, write or delete performs at most one host state operation, with the existing bounded state-store request pattern and no LIST. The host still authorizes access and enforces per-call budgets. Verify the example on the in-process S3 emulator.

Public status and SDK additions follow [ADR 0080](../../adr/0080-one-plugin-system-three-tiers.md). Preserve C ABI layout, WASM and gRPC bytes, route permissions, and all existing index pins. Each slice goes through the repository gate, independent review and CI before squash merge.

## Test plan

Run the catalogue and status regressions before their implementation and check the published table against the catalogue. Exercise explicit ownership with a route outside its usual prefix and a disabled route that still reserves its path. Boot the reference library with and without its required grant and exercise tenant isolation over REST.

## Switch

The status and ownership changes apply to existing plugins. Running the reference library requires explicit `OSS_PLUGINS` policy, as with any native library.
