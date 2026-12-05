# Reserve against the reader that is searched

A coordinator-local shard search estimates scratch on its published reader
before acquiring a newer or overlay view. It then searches the final view,
which can have more documents. Resolve that view before asking the caller to
reserve search scratch. This applies to every search; vector overlay ingestion
is not added or claimed.

## Acceptance criteria

- AC-1: a numeric-only overlay with 200 additional documents increases the
  actual top-hit window reservation. A caller granting only the published
  reader's reservation receives 429 before engine query execution.
- AC-2: no storage API call, timer, format, visibility mode or default is added.
  A warm ready-overlay refusal adds zero operations of every kind and zero read
  bytes. A cold refusal can perform existing freshness checks/reopens/reads
  before scratch admission; rejected-request cost is not claimed unchanged.
  Existing published/overlay search behavior stays covered by the full gate.
  Freshness and overlay construction keep their existing independent budgets;
  this reservation covers the query engine's scratch on the selected view.

[ADR 0004](../../adr/0004-bounded-memory-and-streaming.md) and
[overlay architecture](../../adr/0035-the-tail-overlay-is-on-by-default.md) apply.
