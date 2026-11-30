# 0092: Background work calls the node's own routes in process

**Status:** Proposed

## Context

Work a node does for itself, with no client asking, is the same work a route does: the index state management runner rolls an alias over and takes a snapshot, as `POST /{alias}/_rollover` and `PUT /_snapshot/{repo}/{name}` do. Those routes' handlers take a `Request` and a `Response`: they reserve their memory through the request's body, check the path and query as the router does, and one hands the request on to index-creation hooks. A second, request-free entry for each route would duplicate its checks and effects, and the two would drift. The alias, delete and settings actions did get a small request-free entry because each route's work was already separate from its request; rollover and snapshot are not, and moving them apart touches index creation, a high-risk path.

## Decision

`oss_rest::Local`, from `Server::local()`, calls the server's own router with a synthesized request and returns the status and body the route wrote (`Local::call(method, target, content_type, body)`). The request goes through the route's own path and query checks, the content-type and size limits, and the route's handler, so the route is the single place its rules live. What differs from a request on the wire: the caller is internal (principal `internal`), so neither the guard nor the authorizer, which decide who may reach a node from outside, is asked; the search queue's admission is skipped; no connection or head buffer is used; the cost scope is not opened, so a local call is not metered as a request. The target and content type must be plain printable text with no space or control character, so a head cannot be injected, and the content-type check is the wire's own.

**Which routes:** a `Local` is built with an allowlist of (method, route template) pairs, `Server::local(&[...])`, and a call to a route outside it is a 403 before the handler runs. Because the guard and the authorizer are bypassed, this is what keeps a target built from stored data (a policy document, an alias name) from reaching another route; a caller passes a fixed template and encodes any segment it interpolates.

**Bounds:** the call reserves from the request-body pool one write buffer, one body buffer with a body, and the reply cap (8 MiB), and is refused with the same 429 when the pool is spent, so the number of calls in flight is bounded by the pool. A reply is kept up to 8 MiB and a route that streams (chunked) is refused. Both refusals arrive after the handler ran, so such an `Err` means the outcome is unknown, and a caller must treat the action as idempotent (the rollover is fenced by the alias CAS, a snapshot name already existing counts as success). This is the one place a response is held whole (ADR 0004 streams a client's): a background call's request body is a small document the caller already holds, and a route that streams is refused, not buffered. A handler that panics is a 500, as on the wire.

A node's background work holds a `Local` set after the server starts (a `OnceLock`), since the router that holds the services is built before the server exists.

## Consequences

- Easier: a background action is a route call with a path and a body; its refusals are the route's, and the action's tests assert the route's own answer. Any later background work (a rollup, a retention sweep) reuses it.
- Harder: an internal caller bypasses the authorizer. The only way to build a `Local` is from the running `Server`, there is no route that exposes it, and it carries no credentials of its own, and its allowlist limits the routes it reaches. The `internal` principal is a label, not an authority: a guard could name a client the same, so a handler never grants anything on it. A call after `shutdown` is refused by the listener's state only if the handler checks it; background work stops with the node.
- Not changed: no S3 request, blob, register or fence; a route's own cost is the call's cost, and each background action names the request-budget row it spends, and background work never adds a per-index timer or a LIST (a sweep that calls a route per index is the cost scaling the invariants forbid).
- A request's connection-level handling (keep-alive, 100-continue, head size limits beyond the synthesized head) does not apply and is not tested through `Local`.

## Alternatives rejected

- A request-free entry per route (the `Reserve` trait through rollover, index create and the creation hooks): exact reuse but touches the index-create path in about six files, and repeats for every route a background action needs.
- A loopback HTTP call to the node's own address: no change to the rest crate, but it needs the node's own address and a credential for a guarded node, or a second unauthenticated listener that any local process could use.
