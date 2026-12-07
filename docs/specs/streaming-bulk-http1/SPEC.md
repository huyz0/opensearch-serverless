# Streaming Bulk HTTP/1.1 request handling

OpenSearch 3.10.0 registers Streaming Bulk on both the deployment and index paths. The standard HTTP/1.1 transport validates request parameters and then refuses the request because its channel cannot stream requests and responses at the same time.

## Acceptance criteria

- AC-1: POST and PUT on `/_bulk/stream` and `/{index}/_bulk/stream` return the stock HTTP 400 validation envelope on the standard HTTP/1.1 listener.
- AC-2: The handler validates `require_alias`, `timeout`, `batch_interval` and `batch_size` in stock order. Invalid numbers and time values retain their number-format cause. Nonpositive batches and unexpected query parameters use the stock diagnostics.
- AC-3: A refused request performs no bulk mutation or object-store request, even if it carries a valid write item. Both route paths use the stock bulk authorization action.

The ordinary `/_bulk` API retains its existing request and response behavior. The full-duplex Streaming Bulk contract is tracked separately for a streaming channel.

[OpenSearch 3.10.0 request handler](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/document/RestBulkStreamingAction.java)
