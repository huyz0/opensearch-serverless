# Plugin contract for non-Rust authors

## Serves

Improvement plan for the plugin system (review of 2026-12-04, slice P7); [plugin-system](../plugin-system/SPEC.md), [extension-abi](../extension-abi/SPEC.md), [ADR 0080](../../adr/0080-one-plugin-system-three-tiers.md). A plugin in another language can be written from `docs/plugin/` alone, without reading the Rust.

## Change

`docs/plugin/` publishes the contract the three tiers already share, and holds it to the code:

- `plugin.proto`: the gRPC service (`Describe`, `Call`) and its four messages, with the field numbers, wire types and status codes the client reads. The per-point payloads stay opaque `bytes` in it, as they are in the code.
- `contract.md`: the byte layout of the `rest` request and response and of the `lifecycle` event (versions 1 and 2), the point table (version, tiers, ceilings), the status codes, and the WASM tier's exports (a core module with `oss_abi_version`, `oss_describe`, `oss_call` and the rest, not a component, so there is no WIT file: one would describe an ABI the host does not load).
- `vectors/*.hex`: one hex line per golden message, for a conformance test in any language.

The byte ABI is unchanged and is the compatibility layer; no format, code path or setting changes. Not in this slice: a manifest check command, and a non-Rust conformance plugin (opt-in and outside `scripts/gate.sh`).

## Acceptance criteria

- AC-1: each golden vector decodes with the real codec to the values named in the test, and encoding those values gives the vector's bytes exactly: `rest_request`, `rest_response`, `lifecycle_v1`, `lifecycle_v2`, `call_request`, `call_response`.
- AC-2: `plugin.proto` names the package, service and rpc whose paths are the client's `DESCRIBE_PATH` and `CALL_PATH`, and each message field's number and type is the one `wire.rs` reads and writes.
- AC-3: `contract.md`'s point table has one row for every point in the catalogue, with the catalogue's version, tiers and ceilings, and no row for a point that is not in it; its status-code table equals `Status`.

## Test plan

`crates/ext-grpc/tests/contract.rs` reads the files under `docs/plugin/`; a doc that drifts from the code fails it. Seen red before the docs exist and with a changed ceiling in the table.

## S3 request budget

None: documentation and a test.

## Switch

None; nothing changes at run time.

## Risks

The tables are text a person edits; the test fails on any mismatch, and a field the test does not read can still drift (the layout prose), which the vectors hold.
