# Reader: an aggregation's `meta`

## Serves

Roadmap R10.2: the `meta` object every OpenSearch aggregation accepts beside its type (`AggregationBuilder.setMetadata`), which the response echoes (`InternalAggregation.metadata`) as the first field of the aggregation's body. Rule REST matches OpenSearch (I-13).

## Change

`oss-reader` parses a top-level aggregation's `meta` object (any JSON object, as `XContentParser.map()` reads it), renders it once as `AbstractXContentBuilder` writes a `Map<String, Object>`: keys in `HashMap` order (`hash_map_order`), integers as written, other numbers as `Double.toString`, strings escaped. `Source` keeps the rendered text by aggregation name; the response writers (`oss-reader` `response.rs` and `oss-coordinator` `search.rs`) write `"meta":{..}` before the rest of the body. A request that gives `meta` and no body to write still writes `"meta":{..}`.

`meta` on a sub-aggregation (written first in its body in every bucket) and on a sibling pipeline aggregation is served too. The response looks a `meta` up by aggregation name, so a name two aggregations share must carry the same `meta` in both, else the request is refused as not served. A `meta` on a parent pipeline aggregation is refused as not served; a `meta` that is not an object fails as the parser does.

## Acceptance criteria

- AC-1: a top-level `meta` object of any depth parses; its text is written by the response as the first field of that aggregation's body, with keys in the order OpenSearch's `HashMap` lists them, integers as written, other numbers as Java prints doubles, and strings escaped.
- AC-2: an aggregation without `meta` writes exactly what it wrote before.
- AC-3: `meta` is written on a single-node search and on a coordinator's merged answer alike, and beside `typed_keys`.
- AC-4: an empty `meta` writes `"meta":{}`; `meta` on a parent pipeline aggregation, or on a name another aggregation gives a different `meta`, is refused as not served; a `meta` that is not an object is a parse failure.
- AC-5: the stock recording steps `geo_bounds with meta`, `geo_centroid with meta` replay equal.
- AC-6: a `meta` on a sub-aggregation is written first in that sub-aggregation's body in every bucket; a `meta` on a sibling pipeline is kept.

## Test plan

`aggs/metric/meta_tests.rs` (AC-1, AC-2, AC-4: parse and write), the coordinator integration test (AC-3), the geo replay in `crates/compat` (AC-5). Each is red first on the current refusal.

## S3 request budget

Unchanged: no blob request is made for a `meta`. LIST 0, HEAD 0, PUT 0.

## Switch

None: a request with `meta` was refused before.

## Risks

`parser.map()` yields a `HashMap`, so key order of an object with several keys follows Java's string hash; held by `hash_map_order` and a test of several keys.
