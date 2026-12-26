# oss-rest

The HTTP edge every role serves through: the server, streaming request-body parsing (JSON and NDJSON) in bounded chunks, streaming response writing, and route dispatch. It knows HTTP and bodies, not search semantics.

## Owns
The HTTP edge: server, streaming request and response bodies, routing.

## Depends on
`oss-mem` for request-body reservations and buffers.

## Entry points
`src/lib.rs`. `Server::start` serves a `Router` (`src/router.rs`) of `Handler`s, each given a `Request` with a streaming `Body` (`src/body.rs`) and a `Response` (`src/response.rs`). `json::Tokenizer` and `ndjson::Splitter` parse bodies chunk by chunk. `Server::local(allowed)` gives a `Local` (`src/local.rs`) that calls the allowed routes in process as an internal caller ([ADR 0092](../../docs/adr/0092-background-work-calls-the-nodes-own-routes-in-process.md)). `RestError` builds OpenSearch's error bodies. Design: [ADR 0006](../../docs/adr/0006-http-stack.md); spec: [docs/specs/http-edge](../../docs/specs/http-edge/SPEC.md).

`Request::tenant()` exposes the same bounded raw `securitytenant` selection as
`Admission::tenant()` and `Authorization::tenant()`. Among accepted HTTP headers,
duplicates, tenant control characters and values beyond 256 bytes remain
malformed at every stage. The HTTP edge rejects invalid UTF-8 and illegal HTTP
control bytes with 400 before admission; the raw tenant parser also retains its
invalid-encoding check. The accessor allocates nothing.

`Router::with_fallback` takes what no route takes, and `Router::with_divert` takes, ahead of every route, what a `Divert` claims by method, path and headers. Both pass the request through as sent (any media type, `filter_path` left alone, body unread). A diverted request also skips the guard, authorizer, request gate and cost scope, because the node it is relayed to judges it ([unlisted-indices](../../docs/specs/unlisted-indices/SPEC.md)).

Routes that choose query parameters based on decoded body content can register deferred validation. They call `Request::check_query_params` before performing the operation, while the edge still parses and bounds the query string.

`Response::send_head` sends a HEAD response with an unknown representation length. It omits the framing headers.

## Deployment

Run nodes behind a buffering load balancer or proxy (ALB, or NGINX with request and response buffering on). It absorbs slow internet clients, so each worker thread only talks to a fast local peer. The node's own slow-peer cutoff (`min_transfer_rate` 8 KiB/s, `slow_grace` 10 s) is a safety net; it charges only time spent blocked on the peer, never time the node spends processing or holding back a big bulk. See [ADR 0006](../../docs/adr/0006-http-stack.md).
