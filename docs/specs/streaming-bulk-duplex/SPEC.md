# Full-duplex Streaming Bulk

OpenSearch 3.10.0 processes Streaming Bulk on a streaming transport. Each input transport piece holds Bulk NDJSON. Each response frame holds the results of one batch as a Bulk response object. The client can read results while it is still uploading.

## Acceptance criteria

- AC-1: The enabled listener serves POST and PUT on the root and named Streaming Bulk paths. HTTP/1.1 chunked requests and HTTP/2 streamed requests use the normal bulk authorization. The default listener keeps the stock non-streaming response.
- AC-2: By default one transport piece forms a batch. The request can batch by count, interval, or whichever bound comes first. Plain JSON frames carry `took`, `errors`, and `items` in request order. The last partial batch is sent when the input ends.
- AC-3: A response batch can arrive while the client withholds the request's final frame. A timed batch can arrive while the client withholds the next frame. Upstream and downstream backpressure never require the complete upload or response to be buffered.
- AC-4: The streaming handler uses the existing write, refresh, ingest and update paths. It validates each complete transport piece before applying it. On an error after a result has been sent, clients can distinguish the truncated stream from a complete response.
- AC-5: Per-request reservations bound input pieces, pending operations and response items before allocation. A slow or disconnected peer releases reservations and follows the existing transport limits and already-acknowledged write semantics.

The native node enables streaming explicitly, as the stock deployment does by selecting the Reactor transport. The authorization rule applies before transport-specific processing.

[Stock Streaming Bulk API](https://docs.opensearch.org/latest/api-reference/document-apis/bulk-streaming/)

Set `OSS_BULK_STREAMING_ENABLED=true` to enable the streaming listener behavior on the node. The setting key is `serverless.write.bulk_streaming.enabled`. Streaming accepts JSON and NDJSON. Compressed inputs, other XContent encodings and `filter_path` still need compatibility work.
