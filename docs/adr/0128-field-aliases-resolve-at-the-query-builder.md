# 0128: Field aliases resolve at the query builder and refuse elsewhere

**Status:** Accepted after three independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice.

## Context

`alias` fields were refused. Beats and ECS templates use them, and Dashboards queries and sorts through them. A name flows as a string through about 60 call sites in about 40 files (queries, sort, aggregations, fetch, highlight and more), and a Lucene term on an alias name matches nothing, silently.

## Decision

1. The alias is a mapping leaf (`path` required, target existing, not an alias, same nested scope) that holds no values; a write to it is 400.
2. The reader resolves it in two places: `to_lucene`, which every query caller reaches, and the search entry for the sort. Both rewrite a clone of the parsed request only for an index whose mapping has an alias.
3. Every other part that reads a field refuses an alias with a typed 400 rather than reading it as unmapped, so no path can silently answer empty. These parts are the next slices.
4. Reviewers: A chose resolving at eight to ten boundaries now; B estimated four to six days across 60 call sites and chose to keep refusing; the tie-break chose a first slice now with resolution in one place and a 400 elsewhere. The majority builds a first slice; the tie-break's shape is adopted.

## Consequences

Search, count, explain, filters and sort work through an alias; aggregations, fetch and the rest need the target's name until they are resolved. Clone cost only on aliased indices. No request of its own.
