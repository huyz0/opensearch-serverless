# Field capability request parity for named indices

Follow OpenSearch 3.10 RestFieldCapabilitiesAction, FieldCapabilitiesRequest
and IndicesOptions. Use only predicates whose answer is independent of
documents, mappings and shard state. Keep the existing named index,
authorization and alias boundaries.

## Acceptance criteria

- AC-1: Missing, empty and comma-only fields return the stock 400 illegal_argument_exception before any storage call. Repeated names select each field once.
- AC-2: Validate expand_wildcards, ignore_unavailable, allow_no_indices and include_unmapped before resolving names. Preserve the distinction between index options and a bare REST flag.
- AC-3: GET and POST accept an empty object and index_filter with empty match_all or match_none queries. Match none retains missing-index errors and otherwise returns empty indices and fields. Reject malformed bodies and refuse other predicates before lookup.
- AC-4: Reuse the existing bounded request recorder. Never scan documents or open extra shards. Valid constant filters cost no more than the plain route and make no warm storage requests. Invalid inputs make zero calls.
