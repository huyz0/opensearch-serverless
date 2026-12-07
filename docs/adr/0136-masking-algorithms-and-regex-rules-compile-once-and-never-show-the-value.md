# 0136: Masking algorithms and regex rules compile once and never show the value

**Status:** Accepted after independent review, 2026-12-07

## Context

[ADR 0101](0101-masked-fields-return-a-keyed-digest-and-are-refused-as-references.md) masks plain field names by a BLAKE2b-256 digest and leaves the stock forms (`field::ALGORITHM`, `field::/regex/::replacement`, wildcard field names) refused, so a role using them grants nothing. Stock roles use them.

## Decision

- **Entries.** A `masked_fields` entry is `field`, `field::ALGORITHM` or `field::/regex/::replacement` (`oss_types::mask`). The field is a dotted path pattern (`*`, `?`) matching the path or a parent of it. Entries covering a path apply in order up to and including the first digest, so a regex that finds nothing never leaves a value a later digest masks; a permission holds at most 100 entries.
- **Algorithms.** BLAKE2B (the default), SHA-224, SHA-256, SHA-384 and SHA-512, each over the salt then the value text, hex. MD5, SHA-1 and the rest of stock's list are refused (the role grants nothing): no crate for them is in the workspace and they add nothing a SHA-2 digest does not.
- **Regex.** The `regex` crate (linear time, no back-references or look-around, so no ReDoS), pattern at most 256 bytes, replacement at most 256 bytes, compiled size at most 256 KiB. Every match in the value's text is replaced (`$1` names a group); a number or boolean is matched by its text and the result is a string.
- **Validation and compile.** The coordinator reads a role's entry as valid only if it parses and its regex compiles under the limits; otherwise the permission grants nothing. The reader compiles a request's entries once, shared by every hit and shard of that request, never per hit. An entry that still fails to compile masks by the default digest, never raw.
- **References.** A masked field stays unqueryable as in ADR 0101 (stock queries the real value, which is a value oracle through the mask). The check reads an entry by its field part and treats a wildcard field as naming any path it could match; two wildcard patterns are refused.
- **Roles that disagree.** Granting permissions must still carry identical entries; a union (a field raw if any role shows it raw) waits for the mapping-aware design of the field-level security slice.

## Alternatives rejected

- Adding an MD5/SHA-1 crate: weak digests for a mask, a new dependency and licence review, no demand.
- A backtracking regex (Java's `Pattern`): ReDoS on a user-supplied pattern.
- Compiling per hit: CPU per document; per request is bounded by the entries.

## Consequences

CPU only, bounded by the source bytes plus at most one regex compile per entry per request (a 256-byte pattern compiles in tens of microseconds). No store request, no switch: a role without masked fields takes no new path, and the new forms grant what stock grants with nothing looser.
