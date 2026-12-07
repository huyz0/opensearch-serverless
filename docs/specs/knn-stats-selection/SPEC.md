# k-NN stats selection

Apply the stock OpenSearch k-NN 3.10.0.0 stats selector syntax to the existing
local stats endpoint. See [RestKNNStatsHandler](https://github.com/opensearch-project/k-NN/blob/3.10.0.0/src/main/java/org/opensearch/knn/plugin/rest/RestKNNStatsHandler.java).

## Acceptance criteria

- AC-1: A comma-separated selection supplied by path or query parameter returns only those stats. No selection and `_all` return the full local set.
- AC-2: Cluster-level selections appear beside `nodes`. An unselected cluster-level stat is omitted. Mixed `_all` and individual names, or unknown names, return the stock 400 error.
- AC-3: Apply `nodeId` lists to this reader's ID, a wildcard over that ID, `_local`, or `_all`. A selector that matches no local node returns a successful empty node set.
- AC-4: Every selection uses the existing local counters and makes zero object-store requests.
- AC-5: Count top-k, minimum-score, and maximum-distance queries separately, with a filtered count for each mode. Exact scoring with the `knn_score` script does not add to these counters.

## Serverless scope

Each response reports the answering reader, whose published name is its ID.
OpenSearch also resolves host, role, and attribute selectors across the
cluster. The reader records a query after vector preflight. Stock can count
some queries it later rejects. Remote vector-build and aggregate native
graph operation statistics remain outside the serverless counters. The
`timeout` parameter retains its existing serverless behavior.
