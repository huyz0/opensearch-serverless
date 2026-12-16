# 0201: Aliases at create are added after the index, and refused when security is on

**Status:** Accepted. Two independent reviews of PR 1945 found the reservation held across the template step and the create-then-fail ordering; both were fixed. Neither disputed the decision below.

## Context

Stock `PUT /{index}` with `aliases` (and a template's `aliases`, which [template-aliases](../specs/template-aliases/SPEC.md) applies the same way) makes the index and its aliases in one cluster state change. Here each alias is its own register and the index is another, so there is no atomic change across them, and `indices:admin/create` does not cover `indices:admin/aliases`.

## Decision

- The alias names and options are checked before the index exists (literal names, no `filter`, `routing` or `is_hidden`), and one read each refuses what stock refuses: an alias named as the index, as an index or data stream, or a second write index. Only then is the index made and each alias added with the alias routes' step. Only a contended alias can still fail afterwards; it answers its own status and names the index as made.
- A request with a security identity that names aliases (or gets them from a template) is refused with 501 before any index is made. Adding aliases needs its own permission check on both the index and the alias, which the create path does not run; refusing is the safe default until it does.

## Alternatives rejected

One atomic multi-register swap (a new protocol across independent registers, with S3 cost). Making the alias first (it would name an index that does not exist). Allowing aliases under security on the create permission alone (a user who may only create could attach any alias, and so read through it).
