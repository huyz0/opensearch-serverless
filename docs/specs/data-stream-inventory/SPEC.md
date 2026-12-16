# Read the data stream inventory

OpenSearch 3.10.0 serves a stream inventory at `GET /_data_stream` and
`GET /_data_stream/{name}`. The REST response describes registered streams
above their backing-index descriptors. Clients can select streams without
creating or refreshing an index.

## Acceptance criteria

- AC-1: Root, an empty `name` query and standalone `_all` return the same
  inventory. The path takes precedence over the query. Other request options
  follow the stock Get Data Streams route.
- AC-2: A concrete selector uses a derived key. Concrete lists retain duplicate
  streams and order the reply by stream name. A missing name returns the stock
  404 envelope. A concrete index or alias outside a stream contributes no row.
- AC-3: A selector containing a wildcard expands stream names and applies later
  exclusions. An unmatched wildcard returns an empty array. A wildcard
  expansion deduplicates stream names. Names beginning with an underscore are
  refused by the stock validation contract except for standalone `_all`.
- AC-4: A stream row preserves its timestamp field, backing-index names and
  UUIDs, generation, status and matching composable template. The wire result
  preserves the `data_streams` envelope, sorting and JSON filtering.
- AC-5: Concrete selections make zero LISTs. Wildcard selections make at most
  one LIST over at most 256 raw keys. A truncated scan returns 429 before
  GETting catalog entries. A wide response holds at most 1,024 backing entries
  and uses one template snapshot. The request reserves memory before retaining
  records and streams the HTTP output. Independent descriptor GETs share a
  bounded round, then distinct backing keys share a second round. Warm inventory
  reads a single composable template marker. Named inventory also charges
  backing lookup and result storage by the number of requested entries.
- AC-6: Existing data stream mutations keep their validation and storage
  behavior. The inventory uses the existing authorization policy and makes
  zero writes, deletes or periodic calls.

[Stock resolver](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/cluster/metadata/IndexNameExpressionResolver.java)
[Stock action](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/action/admin/indices/datastream/GetDataStreamAction.java)
[Request budget](../../adr/0004-bounded-memory-and-streaming.md)
