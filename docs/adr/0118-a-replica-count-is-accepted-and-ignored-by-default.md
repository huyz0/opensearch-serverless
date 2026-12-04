# 0118: A replica count above 0 is accepted and ignored by default

**Status:** Accepted after two independent reviews, 2026-12-04. The subagents were briefed with the code and four options (accept with no switch, refuse with a better message, accept behind a switch default off, accept behind a switch default on), not the author's choice. Both chose accept, default on, switchable.

## Context

Logstash, Beats, client templates and setup scripts send `index.number_of_replicas: 1`, and stock's own default is 1. Every create, template and `_settings` carrying it answered 501. A shard here has one writer and its durability comes from the object store; readers scale by adding search nodes, so a replica count has nothing to act on.

## Decision

1. `index.number_of_replicas` is parsed as stock parses it (a whole number from 0, else 400) and, above 0, accepted at create, in a template and on `_settings`, then dropped. An index reads back 0 and health stays green.
2. The dynamic cluster setting `serverless.indices.replicas.accept` (default `true`) turns the 501 back on. It is one process-wide flag in `oss_coordinator::indices::replicas`, set from the register as the plugin switches are.
3. Rejected: no switch (an operator who wants the strict refusal could not have it); default off (leaves stock tooling broken by default, a compatibility loss with no scale gain); a stored and echoed count (stores and reads back a number nothing honours, hiding the difference less honestly).

## Consequences

- **Cost:** none. No request, stored byte, timer or CPU beyond one integer parse.
- **A client that sends 1 and reads back 0** sees a mismatch; durability is not affected. A `Warning: 299` on an ignored count is a later change.
- **ISM's `replica_count` action** goes through `_settings` and now succeeds for any count.
