# Plugin route ceilings

## Serves

Improvement plan for the plugin system (review of 2026-12-04, slice P2a); [plugin-system](../plugin-system/SPEC.md) AC-5 and AC-16. A route's reservation is what the route says it needs, not the `rest` point's largest ceiling.

## Change

A manifest route may carry `max_in` and `max_out`, whole numbers of bytes. A route that omits one gets the `rest` point's ceiling for it (1 MiB in, 4 MiB out), so every existing plugin behaves as before. A value above the point's ceiling, or zero, refuses the manifest naming the key. The route's request body is bounded and reserved by its `max_in`, and its response ceiling reserved before the call and enforced on the answer is its `max_out`.

The pool is not sized automatically and no default changes (ADR 0004 and 0052: pools come out of the page-cache share at boot); the refusal at pool 0 already names `OSS_EXTENSIONS_PERCENT`.

Not changed: the point catalogue, the wire codec, the status codes, any blob format, the Java shell.

## Acceptance criteria

- AC-1: a route with `max_in` and `max_out` within the point's ceilings is read with them, and a route without them reports none (the point's ceiling applies).
- AC-2: `max_in` or `max_out` that is zero, above the point's ceiling, not a whole number or repeated is refused naming `routes[i].max_in` or `routes[i].max_out`.
- AC-3: a route's effective response ceiling is its declared `max_out` or the point's: an answer over a declared `max_out` is refused (the status is the guard's output-over-ceiling failure, 4xx or 5xx, never 200) and a small one is served; a route that declares nothing keeps the point's.
- AC-4: a request body over the route's `max_in` is refused 413 before the plugin is called, and the reservation held for the call is the route's, not the point's.

## Test plan

AC-1 and AC-2 `crates/ext/tests/it/manifest.rs`, red with the keys unknown (refused as unknown keys today). AC-3 and AC-4 `crates/node/tests/it/plugin_route_ceilings.rs`, seen red with the point's ceiling used for every route.

## S3 request budget

Unchanged: no request is added or removed. Memory: a route that declares a smaller `max_out` holds less of the `Extensions` pool for each call in flight.

## Switch

None: a route that declares nothing behaves as before, so there is no downside for a switch to hold back.

## Risks

A plugin author declaring a ceiling below what the plugin answers gets `plugin_malformed` on those answers; the manifest is the plugin's own statement, and the status route shows the failure.
