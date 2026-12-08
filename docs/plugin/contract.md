# The plugin contract

What a plugin in any language needs, held to the code by `crates/ext-grpc/tests/contract.rs`
([spec](../specs/plugin-contract/SPEC.md)). A plugin is one manifest (JSON, see `crates/ext/src/manifest.rs`)
and a module that answers calls on the points the manifest names. Three tiers load a module:
`native` (a dynamic library over a C ABI), `wasm` (a core module) and `grpc` (an out-of-process
server). The bytes of a call are the same on every tier; `docs/plugin/vectors/*.hex` holds one
golden message of each shape below, as one line of lower-case hex.

## Points

A manifest names each point it serves with the version the host serves. A call carries at most
`max_in` bytes in and returns at most `max_out` bytes; a route may lower them with `max_in` and
`max_out` in the manifest.

| point | version | manifest tiers | max_in | max_out | activation |
|---|---|---|---|---|---|
| `rest` | 1 | native, wasm, grpc | 1048576 | 4194304 | registry |
| `lifecycle` | 1 | native, wasm, grpc | 16384 | 0 | registry |
| `analyzer` | 1 | native, wasm | 1048576 | 4194304 | pinned_wasm |
| `ingest` | 1 | native, wasm, grpc | 4194304 | 4194304 | reserved |
| `query` | 1 | native, wasm, grpc | 65536 | 262144 | reserved |
| `pipeline_agg` | 1 | native, wasm, grpc | 4194304 | 4194304 | reserved |
| `script` | 1 | native, wasm | 1048576 | 1048576 | reserved |
| `agg` | 1 | native | 4194304 | 4194304 | reserved |
| `job_run` | 1 | native | 4096 | 0 | registry |
| `membership` | 1 | native, grpc | 4096 | 1048576 | registry |

For a `registry` point, the host calls the plugin when its route, subscription, job or provider is
configured and triggered. `pinned_wasm` requires an index pin and uses the analyzer module path.
`reserved` entries pass manifest validation for the listed tiers but have no dispatcher, so a plugin
that names one is refused at load (ADR 0197). `rescore` and a manifest `mappings` key are not points yet;
they wait for a plugin that needs them.
`ingest` requires a named consumer before activation and will operate on document batches of up to
1,000 documents and 4 MiB, with a result for each document. A gRPC process that needs a schedule
runs its own and calls the node's public API.

For each ready policy plugin, `GET /_plugins/_serverless/plugins` reports its declared `points`
with their version and activation, and its granted `capabilities` with an `implemented` boolean.
The boolean reports whether the host implements the grant for that plugin's tier. Per-call
authorization and budgets still apply. The production host implements `identity` (the tenant the call serves) and `log` (one clean line of at
most 1,024 bytes, at most 20 a second for a plugin). `metrics` has no host call: a manifest asking for it
is refused at load until a plugin needs it. WASM's `oss.log` import is separate.

## Status codes

A module returns one of these from a call. Over gRPC the `status` field is the code without its
sign (`1` is `-1`).

| code | meaning |
|---|---|
| `0` | success |
| `-1` | the output does not fit; final |
| `-2` | malformed input for the point |
| `-3` | unknown point or version |
| `-4` | the module refused an over-limit input |
| `-5` | the module stopped because cancellation was signalled |
| `-6` | the module failed; optional UTF-8 detail follows |
| `-7` | a call arrived before a successful init |

## gRPC

`plugin.proto` is the service. A message goes in one uncompressed gRPC frame (flag `0`, four-byte
big-endian length). `Describe` answers the manifest (at most 16 KiB). `Call` carries the point name,
the point's input bytes and the most output bytes the host accepts. Unknown fields are skipped; a
field that appears twice or with the wrong wire type is refused. Vectors: `call_request`, `call_response`.

## The `rest` point

Little-endian, version byte `1` first. Every count and length is checked against a ceiling before
anything is allocated, and bytes left over after the last field are refused.

Request: `version u8`, `method u8` (1 GET, 2 POST, 3 PUT, 4 DELETE, 5 HEAD), `tenant` string,
`action` string, `path_params` pairs, `query` pairs, `headers` pairs, `body` bytes.

Response: `version u8`, `status u16` (100 to 599), `headers` pairs, `body` bytes.

A string and the body are a `u32` length then that many bytes (a string is UTF-8). Pairs are a `u16`
count (at most 64) then, for each, a name string and a value string. A part is at most 8 KiB.
Vectors: `rest_request`, `rest_response`.

## The `lifecycle` point

A one-way notification; the answer is empty. Version `1`: `version u8`, `kind`, `tenant` and `index`
(each a `u16` length then UTF-8, at most 1,024 bytes), `at_ms u64` (milliseconds since the epoch).
Version `2` is version 1 followed by `data` (a `u16` length then UTF-8, at most 8 KiB); an event with
no data is always sent as version 1. `settings.changed` carries a JSON object of the plugin's declared
settings and their effective values in `data`. Vectors: `lifecycle_v1`, `lifecycle_v2`.

## The WASM tier

A core module (not a component, so there is no WIT file) that imports `oss.log(ptr, len)`,
`oss.cancelled() -> i32` and, for a plugin, `oss.host_call`, and exports `memory`,
`oss_abi_version() -> i32`, `oss_describe() -> i32`, `oss_input_region() -> i32`,
`oss_output_region() -> i32`, `oss_result_len() -> i32` and `oss_call(point, in_len, out_cap) -> i32`.
The host writes the input at the input region, calls `oss_call`, then reads `oss_result_len()` bytes
from the output region. See [extension-abi](../specs/extension-abi/SPEC.md).
