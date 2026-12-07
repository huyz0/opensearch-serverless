# Grok pattern discovery

Serve the built-in pattern catalog published by OpenSearch 3.10.0 at `GET /_ingest/processor/grok`. Clients can inspect named regular expressions and request a stable sorted view.

## Acceptance criteria

- AC-1: The stock route returns a JSON object with all 312 built-in pattern names and their matching expressions under `patterns`. The default view preserves the pinned release's catalog order and `s=true` sorts by the names.
- AC-2: The stock sort option and REST filter work together. The endpoint refuses unknown options and uses the stock ingestion action for authorization.
- AC-3: The pattern catalog is built into the node. A request streams the fixed entries without object-store calls. A sort admits at most one reference per pattern before collecting them.

The expressions come from the public OpenSearch 3.10.0 Grok pattern bank and were checked against a stock node running that release. Native Grok pipeline processing remains an open parity item.

The Apache-2.0 catalog in `crates/node/src/pipeline_route/grok_patterns.jsonl` preserves the release bank with the OpenSearch and Elasticsearch attribution in `crates/node/src/pipeline_route/grok_patterns_NOTICE.txt`. Its entries follow `Grok.loadBuiltinPatterns` and the 20 resource files in the [OpenSearch 3.10.0 Grok pattern directory](https://github.com/opensearch-project/OpenSearch/tree/3.10.0/libs/grok/src/main/resources/patterns). Both field order and expression values were compared with the live stock default and sorted responses.
