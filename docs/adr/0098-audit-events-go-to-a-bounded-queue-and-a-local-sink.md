# 0098: audit events go to a bounded queue and a local sink

**Status:** Proposed (needs an independent review before it is accepted)

## Context

The security plugin's audit log records who tried what. Events arise on the request path (the guard and the route authorizer), where a slow sink must not delay a request, memory must stay bounded, and the object store must see no request: S3 requests are the bill, and an audit line per request would scale with traffic.

## Decision

The guard and the authorizer push a small event into a bounded queue (default 4,096). One task drains it and writes JSON lines to standard error or to a file. A full queue drops the event and counts it; the count is visible in `GET /audit`. Defaults enable only the categories that signal trouble (`FAILED_LOGIN`, `MISSING_PRIVILEGES`). Events never hold a header value, a body or a password. Configuration is environment, read at start, not a stored document.

## Alternatives rejected

- Writing audit events to an index through the doc sink: one write per event, requests scale with traffic, and an audit write can itself fail a request. Left for a later opt-in with batching.
- An unbounded or blocking queue: memory or latency grows with a slow disk.
- A stored audit configuration with `PUT /audit/config`: needs a cluster-wide store read per node and a cache; the environment is enough for a node set that restarts together.

## Consequences

Audit is per node and local: collecting it is the operator's log shipper's job. Under overload events are lost rather than requests slowed, and the loss is counted so it is not silent.
