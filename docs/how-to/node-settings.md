# Configure a node: `opensearch.yml`, `-E` and the legacy variables

A node reads its node-local values (store, node id, ports, memory sizing, TLS, membership) the way stock OpenSearch reads node settings ([ADR 0217](../adr/0217-node-settings-read-like-stock-opensearch.md), [spec](../specs/node-settings-file/SPEC.md)).

**Order, highest first:** `-E key=value` on the command line, and environment variables named like settings (lower case with a dot, as the stock Docker image maps them); `opensearch.yml`; the legacy `OSS_*` variable; the default.

- **The file** is `$OPENSEARCH_PATH_CONF/opensearch.yml` (default `config/opensearch.yml`); no file is fine. Keys may be nested or flat and dotted; a list is joined with commas. `${VAR}` and `${VAR:default}` take the process environment, an unset name with no default refuses the start. `force.<key>` sets `<key>` over everything in the file.
- **`-E`** is `-Ekey=value` or `-E key=value`. An empty value or a key named twice is refused, as in stock.
- **Keys** are in `names.tsv` beside the code: `node.name` and `cluster.name` as stock names them, `serverless.node.<name>` for the rest, `serverless.membership.k8s.<name>` for the Kubernetes provider. Stock's `discovery.seed_hosts` (a list, or one comma-separated string) names the seeds of the `seeds` membership provider. Stock's `network.host`, `http.host`, `http.port`, `transport.host` and `transport.port` fill the two listen addresses (an address literal or `_local_`; a port range uses its first port).
- **Refused:** a cluster or index setting in the file (set it with `PUT /_cluster/settings`) and an unknown `serverless.*` key. A key outside `serverless.` that the node does not use is warned about and ignored, so a stock file boots.
- **Legacy variables** (`OSS_STORE`, `OSS_FS_ROOT`, and so on) still work, lowest of all; each one set is named in a start-up warning with the key that replaces it, or says it is ignored when a higher layer sets the key.

**Adding a node-local value:** read it by its `OSS_*` name through the boot lookup as today, and add one row to `names.tsv`; `scripts/check-node-settings.py` holds the rows to the code. An operational knob is not a node setting: make it a [persisted setting](add-a-setting.md).
