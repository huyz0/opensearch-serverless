# oss-plugin-sdk

What a Rust plugin library links to speak the C ABI of `oss_ext::c_abi`: implement [`Plugin`] and write `export_plugin!(MyPlugin);`. The macro exports the five symbols the loader looks for, each wrapped in `catch_unwind`, and the SDK turns the host table into a [`Host`] the plugin calls.

## Owns
`export` (the five entry points and their panic wrapper), `host` (the typed handle over the host table), the `Plugin` trait and the `export_plugin!` macro.

## Depends on
`oss-ext` (the ABI types and the status and host-error codes).

## Entry points
`Plugin`, `Host::call`, `export_plugin!`. Not yet here: installing the host's `alloc` as the global allocator (the manifest keys `allocator`, `threading` and `panic` are not read by the loader yet). Spec: [docs/specs/plugin-system](../../docs/specs/plugin-system/SPEC.md); decision: [ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md), section 1a.
