# 0101: masked fields return a keyed digest and are refused as references

**Status:** Proposed

## Context

Stock field masking returns a hash of a field's value instead of the value. Like a hidden field ([ADR 0097](0097-field-level-security-by-exclude-list-hides-source-and-refuses-references.md)), a masked field leaks through any request that mentions it, since a term query or terms aggregation on it answers by the real value. The node serves hits from stored `_source` and has no per-role view of the index.

## Decision

A masked field is replaced in each returned hit's source by the hex of BLAKE2b-256 over the salt then the value text, where the salt is a setting (default stock's). Only plain field names are supported. The rewrite is part of the source filter the reader applies to every hit, so it runs after `_source` includes and excludes and cannot be undone by them. A request that references a masked field is refused exactly as for a hidden field, and granting permissions must agree on hidden and masked fields.

## Alternatives rejected

- Masking only the top level: nested paths and arrays of objects would leak.
- Allowing queries on masked fields as stock does: the node would have to match against digests, which needs an index of digests.
- The stock algorithm and regex forms (`field::/re/::replacement`): left refused, so a role using them grants nothing rather than something looser.

## Consequences

The digest is keyed by the salt, so equal values mask equally (stock's behaviour, and the reason a short value is guessable by anyone holding the salt, which is public by default). The digest is not byte-identical with stock's. No store request; no switch, since a role with no masked fields takes no new path.
