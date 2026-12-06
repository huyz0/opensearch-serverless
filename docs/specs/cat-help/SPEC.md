# CAT endpoint help

OpenSearch 3.10.0 serves a plain-text CAT route index at `GET /_cat`. The Rust node lists the stock CAT routes it can serve with its configured roles and feature switches.

## Acceptance criteria

- AC-1: The route returns HTTP 200, `text/plain; charset=UTF-8`, and the stock marker and line layout. Served CAT routes appear in stock order and use stock placeholder names.
- AC-2: The body remains plain text when `format` is supplied. An unsupported query parameter or malformed common response boolean receives the stock 400 error.
- AC-3: The help includes a gated route only while its switch is on. It does no object-store work and exposes no index or node names. Under security it follows the CAT `all_access` rule in [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md).

- AC-4: The standalone reader and the assembled node both serve help. A configured plugin cannot take the built-in help route. CAT paths wired with fleet membership appear in help for the assembled node.

## Test plan

Check the text marker, content type, route filtering, a query parameter error, a live switch and object-store counters. Compare with the OpenSearch 3.10.0 `GET /_cat` response.
