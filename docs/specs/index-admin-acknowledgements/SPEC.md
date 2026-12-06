# Index administration acknowledgements

OpenSearch 3.10.0 gives a stable JSON body when a concrete index is created or deleted. Match those bodies at the existing REST boundary so clients and differential replays receive the same fields.

## Acceptance criteria

- AC-1: A successful PUT /{index} returns HTTP 200 with acknowledged, shards_acknowledged, and the JSON-encoded index name. The descriptor still uses the requested primary shard count.
- AC-2: A successful DELETE /{index} returns HTTP 200 with acknowledged. This also covers a missing concrete index skipped by ignore_unavailable=true.
- AC-3: The stock replay compares both acknowledgement bodies directly. Create and delete retain their existing authorization and object-store calls.

## References

[Create Index API](https://docs.opensearch.org/latest/api-reference/index-apis/create-index/) and [Delete Index API](https://docs.opensearch.org/latest/api-reference/index-apis/delete-index/).
