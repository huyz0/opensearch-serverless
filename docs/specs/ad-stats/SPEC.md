# Spec: anomaly detection stats routes

Compat gap AD-1: `GET /_plugins/_anomaly_detection/stats`, `/stats/{stat}`, `/{node}/stats` (and `/{node}/stats/{stat}`) answered 400 `no handler`. The Dashboards anomaly detection overview calls them. Shapes recorded from stock 3.10.0 in `fixtures/stock-plugins/ad.json` (steps 47 to 50 and 84).

## Decision

The answer is the plugin's: cluster-level `detector_count`, `hc_detector_count`, `single_stream_detector_count` and six index statuses, and under `nodes` this node's counters. A request naming stats (comma separated) answers only those; an unknown name is 400 `request [<path>] contains unrecognized stat: [<name>]`.

Cost: `detector_count` is one read of the detector set. The split into high-cardinality and single-stream detectors needs every detector body (at most 1,000), so it is read only when the request wants it and kept for 60 seconds on the node; a poll of the full stats reads the bodies at most once a minute, never once a request. No LIST, nothing per index.

## Acceptance criteria

- AC-1: the routes answer the recording's shape: counts by kind, `anomaly_detectors_index_status` `green` once a detector exists and `non-existent` before, named stats alone, `_local` as the node, the legacy prefix, and an unknown stat 400.
- AC-2: a request for `detector_count` alone reads no detector body, and a second full request within the minute reads no body either.

## Gaps

- The node counters (`ad_execute_request_count` and the others) are 0 until the runner reports them, where the stock plugin counts real requests; `nodes` is keyed `local`, not a node id.
- The state, job, checkpoint, results and forecast index statuses are `non-existent`: no such system indices exist here.
- `GET /detectors/_match` is not served.
