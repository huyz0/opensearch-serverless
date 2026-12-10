# 0202: A transient cluster setting is stored as a persistent one

**Status:** Accepted. Two independent reviews of the option agreed (one added the refusal of a key named in both sections, the other the warning; both are in the decision).

## Context

Stock `PUT /_cluster/settings` takes `persistent` and `transient`; a transient setting overrides a persistent one and is lost when the whole cluster restarts. Here every setting lives in one persisted register and nodes hold no cluster state, so there is nowhere to keep a value that vanishes on restart. The route answered 501 to any transient section, and a body of `transient` alone was 400, which broke the clients and scripts that send only `transient`.

## Decision

- A `transient` section is merged into the persistent settings and validated as they are (registry checks, lists refused, the plugin check). `persistent` may be absent when `transient` is not empty.
- A key named in both sections is 400, rather than picking a winner stock would hold both of.
- The answer carries a `Warning: 299` saying transient settings are stored as persistent ones; GET lists them under `persistent` and `transient` stays `{}`.
- No S3 request is added: the update is still one read and one swap of the register.

## Alternatives rejected

Keeping the 501 (breaks tools that send only `transient`, for no benefit since durability costs nothing). A separate transient store (needs a cluster-wide restart epoch this design does not have, or per-node state that diverges). A switch to turn the acceptance off (the settings write is itself the register a switch would live in).

## Risks

A setting a script meant to be temporary stays until it is removed (`{"transient":{"k":null}}` removes it); a client that reads back `transient` after a write will not find the value. Both are in the warning and in [compatibility](../compatibility.md). A real transient scope would make the move to `transient` visible in GET, so listing it under `persistent` now is a documented difference to revisit.
