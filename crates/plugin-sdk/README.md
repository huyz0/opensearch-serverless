# oss-plugin-sdk

What a Rust plugin library links to speak the C ABI of `oss_ext::c_abi`: implement [`Plugin`] and write `export_plugin!(MyPlugin);`. The macro exports the five symbols the loader looks for, each wrapped in `catch_unwind`, and the SDK turns the host table into a [`Host`] the plugin calls.

## Owns
`export` (the five entry points and their panic wrapper), `host` (the typed handle over the host table), the `Plugin` trait and the `export_plugin!` macro.

## Depends on
`oss-ext` (the ABI types and the status and host-error codes).

## Entry points
`Plugin`, `Host::call`, `export_plugin!`. `HostAllocator` is a global allocator a plugin opts into: it serves memory from the host's `alloc` and `free` once `oss_plugin_init` ran, so the host counts it (a refusal aborts the library's process, so the limit is a ceiling). Spec: [docs/specs/plugin-system](../../docs/specs/plugin-system/SPEC.md); decision: [ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md), section 1a.

Use `PointNames::parse` at startup to resolve a call's ordinal to a manifest point name. `serve_rest` wraps the shared REST codec around a typed handler. `Host::state_get`, `state_put` and `state_delete` call the host's existing state operations under the plugin's grants and budget. The [preferences example](../../plugins/preferences/README.md) shows the complete build and deployment.
