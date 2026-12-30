# Configure a node: `opensearch.yml`, `-E` and the legacy variables

A node reads its node-local values (store, node id, ports, memory sizing, TLS, membership) the way stock OpenSearch reads node settings ([ADR 0217](../adr/0217-node-settings-read-like-stock-opensearch.md), [spec](../specs/node-settings-file/SPEC.md)).

**Order, highest first:** `-E key=value` on the command line, and environment variables named like settings (lower case with a dot, as the stock Docker image maps them); `opensearch.yml`; the legacy `OSS_*` variable; the default.

- **The file** is `$OPENSEARCH_PATH_CONF/opensearch.yml` (default `config/opensearch.yml`); no file is fine. Keys may be nested or flat and dotted; a list is joined with commas. `${VAR}` and `${VAR:default}` take the process environment, an unset name with no default refuses the start. `force.<key>` sets `<key>` over everything in the file.
- **`-E`** is `-Ekey=value` or `-E key=value`. An empty value or a key named twice is refused, as in stock.
- **Keys** are in `names.tsv` beside the code: `node.name` and `cluster.name` as stock names them, `serverless.node.<name>` for the rest, `serverless.membership.k8s.<name>` for the Kubernetes provider. Stock's `discovery.seed_hosts` (a list, or one comma-separated string) names the seeds of the `seeds` membership provider. Stock's `network.host`, `http.host`, `http.port`, `transport.host` and `transport.port` fill the two listen addresses (an address literal or `_local_`; a port range uses its first port).
- **Refused:** a cluster or index setting in the file (set it with `PUT /_cluster/settings`) and an unknown `serverless.*` key. A key outside `serverless.` that the node does not use is warned about and ignored, so a stock file boots.
- **Legacy variables** (`OSS_STORE`, `OSS_FS_ROOT`, and so on) still work, lowest of all; each one set is named in a start-up warning with the key that replaces it, or says it is ignored when a higher layer sets the key.

**Adding a node-local value:** read it by its `OSS_*` name through the boot lookup as today, and add one row to `names.tsv`; `scripts/check-node-settings.py` holds the rows to the code. An operational knob is not a node setting: make it a [persisted setting](add-a-setting.md).

## Holding stock shards on a member

A member that joins a stock cluster (`serverless.node.coordination: stock`) holds stock shard copies as a Java data node does when `serverless.node.stock_shards` resolves on ([spec](../specs/stock-shards-default/SPEC.md)):

- **Unset:** on for a member that serves no storage mode (`serverless.node.stock_storage` empty) and names `serverless.node.local_copy_dir`; off for one serving hybrid or ebs, or naming no copy directory. The member logs `stock shards on this member` at start with `on` and `why`.
- **`true`:** on; it needs `serverless.node.local_copy_dir` and is refused with the ebs mode. **`false`:** off.
- The copies live under `<local_copy_dir>/stock`, which the member reports as its data path, so the cluster's disk watermarks apply to that disk.
- A member that resolves off while `<local_copy_dir>/stock` still holds a copy does not start: move its copies off first (exclude it with `cluster.routing.allocation.exclude._name` and wait), then delete the directory.
- Searches of its copies take the query share of `serverless.node.memory_bytes`; size it as for a Java data node's search heap.
- The balancer moves copies onto a member as soon as it joins, by peer recovery at the cluster's recovery rate: in a rolling upgrade each upgraded member takes copies back as it returns. A member upgraded from a version where it was off, that named a copy directory and serves no storage mode, becomes such a data node.
