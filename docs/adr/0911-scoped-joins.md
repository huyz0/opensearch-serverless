# 0911. Scoped parent-child joins

## Status

Accepted after independent review, 2026-12-21

## Context

The ordinary join builds ordinals for all parent IDs across segments. A prefix filter on hits leaves that cost in place. Groups with a common parent ID prefix can instead restrict the dictionary merge itself.

## Decision

Expose two opt-in query names for the [scoped join extension](../specs/scoped-joins/SPEC.md). Keep the existing parsers strict for ordinary queries. Use the same parent ID field, scoring and count rules. Use request-local scoped maps so their lifetime fits the search reservation. Reserve space for the ordinal arrays and each segment's dictionary buffers. Apply the existing join restrictions to both query names.

## Consequences

Clients must supply a delimiter when group IDs overlap. This filter provides no authorization. A broad scope can cost more than a warm ordinary join. Repeated searches rebuild the scoped map. The index format and routing stay unchanged.
