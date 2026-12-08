# Dangling index inventory

The fleet serves the stock GET inventory shape over cached live-node membership. Its inventory is empty because index state lives in object storage and the node disks contain only caches and operating files.

## Acceptance criteria

- AC-1: GET returns a JSON object with the cluster name, live node totals and an empty dangling indices array. It makes no object-store calls.
- AC-2: An unknown operation parameter receives the stock 400 error. A missing membership snapshot receives the existing cluster state unavailable error.
- AC-3: The route uses the stock cluster admin action for listing dangling indices under [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md).
- AC-4: Plugin admission reserves the built-in route before membership-backed handlers mount. The live count reads held leases without cloning the membership snapshot.

The serverless storage model has no node-local index source for importing or deleting dangling copies through the POST and DELETE routes. [Architecture](../../architecture.md) and [stock REST action](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/dangling/RestListDanglingIndicesAction.java).
