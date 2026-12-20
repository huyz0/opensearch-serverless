# Quickstart

Run one node on a local directory standing in for the object store, create an index, write documents and search them. Everything here uses the stock OpenSearch REST API; a stock client works the same way against the same address.

## 1. Start a node

```bash
scripts/dev-node.sh build
OSS_STORE=fs OSS_FS_ROOT=/tmp/oss-local-store OSS_NODE_ID=local scripts/dev-node.sh run
```

The node listens on `127.0.0.1:9200`. A directory store is for trying things out; a real deployment points the same binary at an object store ([Cloud setup](../cloud-setup.md), [Deployment](../deployment.md)). With no roles set the node both takes writes and serves searches, so one node is enough to start.

```bash
curl -s localhost:9200/
```

The answer is the stock info body, with version `3.10.0`.

## 2. Create an index and write documents

```bash
curl -s -X PUT localhost:9200/books -H 'content-type: application/json' -d '{
  "mappings": { "properties": {
    "title":  { "type": "text" },
    "year":   { "type": "integer" },
    "vector": { "type": "knn_vector", "dimension": 4 }
  } }
}'

curl -s -X POST 'localhost:9200/_bulk?refresh=true' -H 'content-type: application/x-ndjson' --data-binary $'
{"index":{"_index":"books","_id":"1"}}
{"title":"The pragmatic programmer","year":1999,"vector":[0.1,0.2,0.3,0.4]}
{"index":{"_index":"books","_id":"2"}}
{"title":"Designing data-intensive applications","year":2017,"vector":[0.4,0.3,0.2,0.1]}
'
```

The vectors have four dimensions to keep the example readable; real embeddings have hundreds or more. The node does not compute embeddings: the client sends them.

## 3. Search

```bash
curl -s localhost:9200/books/_search -H 'content-type: application/json' -d '{
  "query": { "match": { "title": "data" } }
}'
```

`refresh=true` makes the bulk visible to any search that starts after the answer. Without it a write becomes searchable within about a refresh interval (one second by default); see [Writes, visibility and durability](concepts.md). A vector search uses the stock `knn` query:

```bash
curl -s localhost:9200/books/_search -H 'content-type: application/json' -d '{
  "query": { "knn": { "vector": { "vector": [0.1,0.2,0.3,0.4], "k": 2 } } }
}'
```

## Where to go next

- What an operation costs in object-store requests: [Request budgets](../request-budgets.md).
- What differs from stock OpenSearch, and what is refused: [OpenSearch compatibility](../compatibility.md), [Plugin status](site:generated/plugins.md).
- Knobs: [Settings reference](site:generated/settings.md). Operational settings are persisted cluster or index settings, set through the settings API.
- Millisecond acknowledgements, with data on node disks across zones: [EBS mode at a glance](ebs/index.md).
- Common questions: [FAQ](faq.md).
