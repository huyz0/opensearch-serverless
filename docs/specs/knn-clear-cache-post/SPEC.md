# Stock POST clear-cache and local cache semantics

The stock 3.10 recording in `fixtures/compat/knn-options/knn-plugin-api.json`
uses `POST /_plugins/_knn/clear_cache/{index}`. The node registered only GET.
Serve POST with the existing handler and its index-level permission, keeping
GET as a documented compatibility alias for clients of earlier Rust nodes.
This follows [ADR 0086](../../adr/0086-knn-engines-and-models-are-native.md)
and the [route authorization decision](../../adr/0051-authorization-at-the-route-by-action-table.md).

The operation releases this node's open shard handles and their memory
charge. It does not evict shared page-cache pages or interrupt searches
holding a handle. Discovering the shard count opens shard zero: a warm
clear makes zero storage requests, while a cold clear incurs the normal
open reads before releasing it. No native Faiss graph-cache semantics are
claimed. Literal names and comma-separated names are served; aliases and
wildcard expansion remain outside this change.

## Acceptance criteria

- AC-1: the assembled HTTP node replays stock's POST success and missing-index
  fixtures, including the recorded `_shards` answer and 404 error.
- AC-2: POST releases the open shards and their memory charge; the next
  search reopens them. A warm clear makes zero storage requests.
- AC-3: GET retains the previous behavior; a cold clear reads storage to
  discover shards, leaves no open shard or memory charge and writes nothing.
- AC-4: both methods require `indices:admin/knn_clear_cache_action` on each
  named index. A user granted only that action succeeds on its index and
  receives 403 for an index its role does not grant.
- AC-5: with k-NN routes disabled, POST is an unknown route.

## Verification

Use HTTP tests over the in-process S3 emulator and the existing stock fixture.
The focused regression must fail on the previous registration before the fix.
No production storage, release, deployment or on-disk format change.
