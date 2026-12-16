# Spec: ISM explain without an index

Compat gap ISM-2: `GET|POST /_plugins/_ism/explain` with no index explains every managed index (recorded from stock 3.10.0: the answer is the per-index entries plus `total_managed_indices`).

## Decision

The names come from the managed set's marker (one read), sorted, paged by `from` (default 0) and `size` (default 20, at most 100) and `sortOrder=desc`; each listed index costs the one managed-document read an `explain/{index}` costs. `total_managed_indices` is the number managed in all. A `queryString` is refused 400 rather than ignored. No LIST.

## Acceptance criteria

- AC-1: the index-less route lists the managed indices in name order with the plugin's entry shape, pages them, reports the total managed, and refuses a `queryString`.
