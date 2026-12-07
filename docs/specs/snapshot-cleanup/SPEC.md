# Clean up a native snapshot repository

OpenSearch 3.10.0 exposes `POST /_snapshot/{repository}/_cleanup`. A native shallow snapshot stores a state register and a generation-specific marker. A crash after releasing its state can leave a marker behind.

## Acceptance criteria

- AC-1: The POST route validates `timeout`, `cluster_manager_timeout`, and the deprecated `master_timeout` in stock order. A request can supply an unused body. A missing repository returns the stock repository error, and a read-only repository refuses cleanup.
- AC-2: A requested native cleanup visits a bounded page of the named repository's generation-specific markers. It removes a marker only when its state is released or names a different generation. It preserves held, unreadable, legacy, unrecognized, and other-repository objects.
- AC-3: The response reports `results.deleted_bytes` and `results.deleted_blobs`. A successful repeat with no obsolete markers returns zeros. A listing beyond the supported bound returns an error before deletion.
- AC-4: The route requires the stock repository cleanup action. It performs no periodic work, touches no shard data, and uses one repository lookup and one bounded marker listing with one named register read per candidate. A nonempty deletion uses a single object-store batch when the store supports it.

Cleanup covers the native generation marker lifecycle in [the shallow snapshot ADR](../../adr/0042-snapshots-taken-shallow-first.md). The external stock-format target allows only export writes under [the stock export ADR](../../adr/0062-a-snapshot-is-exported-to-a-stock-repository-by-copying.md). Its owning cluster runs cleanup.

[Stock REST handler](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestCleanupRepositoryAction.java)
