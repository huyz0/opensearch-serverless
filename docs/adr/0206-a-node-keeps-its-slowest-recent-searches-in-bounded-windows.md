# 0206: A node keeps its slowest recent searches in bounded windows

**Status:** Accepted after two independent reviews (2026-12-11), briefed with the diff and not the conclusion. Both required the lock-time, tenant-text and memory-figure fixes below and found no unbounded key; one found the route missing from the authorizer's all-access list, which is fixed.

## Context

An operator asks which searches, which tenant and which caller made the time. The per-request profile answers it only if the caller asked. Hundreds of nodes, millions of tenants and caller-chosen ids mean any state keyed by tenant or by `X-Opaque-Id` can grow without bound, and the stock plugin's labels would have the same fault.

## Decision

- Each node records every `_search` into windows of fixed length (`serverless.insights.window_millis`, default 60 s), keeping `windows` closed ones (default 5). A window keeps the top `top_n_size` records (default 10) for each of latency, store time and store bytes, and the worst three searches of up to `tracked_tenants` tenants (default 1,000, at most 2,000); the tenant with the least worst search gives way to a worse one.
- Tenant and opaque id are never the key of unbounded state or a metric label: the tenant map is capped, an opaque id is only a cut text on a record. A search that fails below 400 names no tenant.
- A record is built outside the lock and only when it makes a list; a read copies pointers under the lock and does the rest outside.
- `GET /_insights/top_queries` is in the all-access list: it serves query text and ids of every tenant on the node. Setting `serverless.insights.enabled`, dynamic, default on (recording 0.5 microseconds in the store; no whole-search difference could be told from noise on one client).
- Cluster-wide views are one on-demand call per node merged by the asker, so no node holds another's state and nothing is sent when no one asks.

## Refused

- A label or a metric series per tenant or opaque id: a series per caller.
- A shared store of records in the object store: a request per search.
- CPU and memory ranking now: no safe thread CPU clock in the tree.

## Consequences

- Memory is bounded at about 49 MiB per node at defaults in the worst case, about 150 MiB at the setting maxima, usually a small part of it.
- A search carries a thread-local note of the first 2,048 bytes of its body, copied only when its record is kept.
- The records are of one node; the answer after a restart is empty.
