# gRPC k-NN search

## Contract

Extend the existing opt-in gRPC frontend's unary `SearchService/Search` with
stock `KnnQuery` translation. Keep the vendored schema pin unchanged. Forward
through the existing REST loopback, authorization, coordinator and common k-NN
parser. Do not add an ANN implementation or mapping semantics.

Credentials and tenant metadata use the bounded HTTP header translator. Verified
peer/certificate identity and the gRPC transport use the existing authenticated
connection preface (ADR 0140), never client-supplied identity headers. A vouched
call without its scoped client fails closed before opening an upstream connection.

Supported fields are `field`, `vector`, `k`, `min_score`, `max_distance`,
`filter` using the frontend's covered query types, `boost`, `rescore` (boolean
or context with `oversample_factor`) and `expand_nested_docs`. Preserve optional
zero/false presence and conflicting modes so shared REST validation decides.

`method_parameters` remains `UNIMPLEMENTED` pending separate gRPC qualification
of HNSW query tuning. `x_name` remains unsupported with the other named-query protobuf
fields. Nested query containers remain unsupported. A k-NN query anywhere in
`ServerStreamSearch` is refused before loopback: paging a fresh top-k on each
page is not a qualified streaming contract. These refusals name their paths.

Missing field and nonfinite protobuf floats are `INVALID_ARGUMENT` before
loopback because they cannot form a meaningful REST representation. Other
invalid requests use shared REST validation and its existing gRPC status/error
body conversion. Empty and omitted repeated vectors have the same wire form and both map to
`vector: []`, stock's empty-vector refusal. The distinct omitted-vector REST
error is not representable on this protobuf wire.

## Acceptance criteria

- AC-1: unary protobuf mapping preserves vector values, optional modes, filters, boost, rescore and nested expansion; malformed and unsupported fields fail explicitly.
- AC-2: public gRPC calls compare hit ids, scores, totals, source and shard outcomes with equivalent REST calls and pinned stock 3.10 k-NN fixtures, including filtering and parameter/failure boundaries.
- AC-3: real secured gRPC allows an authorized vector search and refuses missing credentials and an unauthorized index through the existing authorization path.
- AC-5: packed vectors, many small vector queries, and worst-case finite float text are admitted against the existing per-call memory reservation before dynamic decoding; public allocator tests cover an admitted boundary, its next count and amplification attacks.
- AC-4: unsupported query options and streaming k-NN never reach loopback; rejected frontend requests make zero blob calls, and supported gRPC searches cost the same blob requests as REST searches.

## Evidence and risks

Primary recordings: `fixtures/compat/knn-search/knn-search-{l2,cosine,innerproduct}.json`
and `fixtures/compat/knn-options/knn-lucene-query-options.json`, OpenSearch
3.10.0 build `b9f09249b4a9922f0d0bc5bb8f62f90cf95e5eea`.
The protobuf pin is `crates/edge/proto/PIN`. Hit scores restore float precision
before widening to the protobuf double, as stock 3.10
[SearchHitProtoUtils.processScore](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/modules/transport-grpc/src/main/java/org/opensearch/transport/grpc/proto/response/search/SearchHitProtoUtils.java#L154)
widens [SearchHit.getScore](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/search/SearchHit.java#L304).
Document numbers retain their source precision. Existing frontend response/status
mapping and memory reservation remain in force (ADR 0058). No defaults,
quotas, deployment configuration or S3 mechanisms change. A wire preflight estimates vector slots, message/field structure and string
expansion against the existing four-message reservation before dynamic decoding.
Requests exceeding that reservation are `RESOURCE_EXHAUSTED`; no new setting
or quota is introduced. The vector tests qualify the new request paths; whole-response decoding and
other prior reflection paths are not measured by this probe.
