# oss-ext-grpc

The client of out-of-process plugins over gRPC (a plugin in another process or language, reached over a Unix socket, or over TCP with mutual TLS: `GrpcClient::tcp` with `Tls::from_pem`). It carries the same bytes as the other tiers: `Describe` returns the manifest, `Call` runs a point.

## Owns
`wire` (the `Describe` and `Call` messages and the gRPC frame, read under a bound), `call` (one unary call under a deadline and a response bound), `client` (the worker thread and connection, started by the first call), `plugin` (a `NativeInstance` whose tier is `grpc`).

## Depends on
`oss-ext` (the contract and the failure types), `h2`, `http`, `bytes`, `tokio` (a current-thread runtime in one worker thread).

## Entry points
`GrpcClient::new` (opens nothing), `GrpcClient::describe`, `GrpcClient::call`, `GrpcPlugin::load`. A timeout answers 504, an unreachable or dropped plugin 503, a broken or oversized answer 502, the plugin's refusal of the input 400. Spec: [docs/specs/plugin-system](../../docs/specs/plugin-system/SPEC.md) (AC-9, AC-12); decision: [ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md). Not yet here: TCP with mutual TLS, the node's policy and status wiring, and the `Extensions` pool reservation.
