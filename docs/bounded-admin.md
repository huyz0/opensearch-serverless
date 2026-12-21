# Bounded stream, task and clone APIs

These operations require administrator access under security. Stream and clone
requests also require an unscoped connection. Use the named operations on
a writer with coordination enabled. [Acceptance tests](specs/stream-operations/VERIFIED.md)
cover the storage costs and refusal paths.

## 15 · Stream commit statistics

```http
GET /_data_stream/logs/_stats?size=8
GET /_data_stream/_stats?size=8
```

Pass the returned `next_token` on the same path until it is null. The
default size is 8, with 1–16 allowed. Discovery inspects at most that many
raw names with one LIST and up to that many descriptor GETs. A named
request reads one stream descriptor without a LIST. Either path examines
at most size backing descriptors and size live shard commits, one GET each.
There is no periodic rollup. A complete walk costs work proportional to
the number of candidates and commits.

**All counters are page scoped.** Global walks return at most one stream
per page. Keep going on empty pages. Group rows by data_stream and
stream_revision. Add store_size_bytes, docs_count and backing_indices.
A backing index counts on the page containing its first shard only. Count
the stream once when stream_complete is true. Keep the best N such totals
for a global top N. Never add a repeated page twice. Use start_backing and
start_shard to identify the page position.

Committed lengths and document counts can lag recent writes. A missing
commit means zero published data per CAT accounting. Unknown lengths or
counts propagate as null. maximum_timestamp is null with timestamp_available
false because current commits carry no timestamp maximum. To measure that
separately, use a max aggregation over the stream timestamp field at search
cost. Pages can observe different commits. A changed stream register or
mid-backing descriptor returns 409. Restart that walk and discard its
earlier totals. Discovery has no catalog-wide snapshot.

## 16 · Rate changes for background tasks

Start reindex, update by query or delete by query with
`wait_for_completion=false&requests_per_second=500`. The rate is optional.
Use the task ID returned by the owner node.

```http
POST /_reindex/node-1:42/_rethrottle?requests_per_second=200
POST /_update_by_query/node-1:43/_rethrottle?requests_per_second=100
POST /_delete_by_query/node-1:44/_rethrottle?requests_per_second=-1
```

Use integer rates from 1 to 1,000,000 documents per second or -1 for
unlimited. Send changes directly to the task node. A remote ID returns
409. The submitter must match, and the action must match a running task.
Finished, cancelled, unknown and mismatched tasks return 404. Rate changes
are in memory, ordered by receipt, with no store traffic or retry service.
Concurrent updates can overtake each other. Check the current task status.

Pacing is per page. The first page of each active slice can run immediately.
Already fetched pages finish at the previous pace. Each fetch adds the
actual hit count to one shared allowance. A task can burst by one page
(up to 1,000 hits) per slice. A short final batch can finish immediately.
This limits sustained work, without promising an exact per-second maximum.
Pauses use the existing task and slice threads before the next page fetch.
They occupy their bounded task slots longer but hold no page or bulk grant.
No extra worker, polling loop or storage timer is created. Speedups,
cancellation and peer failure interrupt waits. throttled_millis sums finished
waits across slices and can exceed wall time. throttled_until_millis estimates
the remaining wait. Task control is lost on owner restart.

## 18 · Detach historical backing indices

```http
POST /_data_stream/_modify
{"actions":[{"remove_backing_index":{"data_stream":"logs","index":".ds-logs-000001"}}]}
```

One request can detach 1–16 distinct historical members of one native stream
with at most 1,024 members and a 16 KiB request body. The current write
index must remain. The stream retains its generation. Detached indices
and their bytes remain accessible by name and continue incurring storage
cost until managed or deleted separately. Removing the stream later will
not remove them. Attachment is refused. A native-looking name can belong
to an older incarnation or a failed rollover. A safe attach needs durable
ownership evidence and rollback protection.

The existing alias reservation protocol publishes the full membership in
one change. It validates each affected descriptor before reserving.
Readers and reverse hints can lag. A conflicting change returns 409.
A transport or hint cleanup error can occur after publication. Read back
the authoritative membership before retrying. No discovery or document
copy is involved. Normal single-detach cost is four GETs and three PUTs
on the emulator. Contention can invoke the existing bounded retry and
reservation recovery protocol.

## 20 · Independent index clone

```http
PUT /logs/_block/write
PUT /logs/_clone/logs-copy?max_copy_bytes=16777216
```

POST also works. Use the existing enabled snapshot restore route on a
cluster that supports object-store indices. The copy ceiling is mandatory.
One ordinary, unbucketed shard with no unit layout, up to 16 files with
known lengths, and at most 16 MiB copied. Large sources, protected system
indices, hidden names and overrides are refused. No shard listing or
document reindexing. Each copied file costs a write plus bounded ranged
reads. The target owns its own blobs. Marked restore guards publication
and uses UUID-scoped cleanup on failure. An interrupted restore can leave
a marked target requiring inspection and deletion before retrying.

The copy captures a published commit. It can exclude in-flight and
unrefreshed writes. A write block does not drain the writer. The target
inherits source mapping and settings, including the write block. Inspect
the target and lift its block separately. Aliases are not copied.
shards_acknowledged is false because the call does not wait for owners.
Split and shrink still require routing and live-document redistribution.
Larger clones need a shared-file lifetime protocol or resumable copy budget.

## 21 · Shallow snapshot clone

```http
PUT /_snapshot/backups/daily/_clone/week
{"indices":"logs"}
```

With snapshot take enabled, select one complete restorable index with
1–4 shards from a shallow serverless capture. The source record, output
and individual registers must fit the 256 KiB working buffers. Global
state is omitted. The target gets a fresh UUID and protective marker.
After publication of that marker the service checks the live incarnation
and compares every selected commit term, file reference and length with
the saved capture. Only matches are published. The saved mapping,
settings and aliases are retained. The operation reads metadata and up
to four commits. It neither lists shards nor copies segment data.

A merge or a newer commit can make an older snapshot ineligible even
when it remains restorable. A changed commit returns 409 and the service
attempts to abort its reservation. Check target status after a failure.
A clone can retain source blobs after the original snapshot is removed.
Current GC pins the index incarnation, so storage retention can be larger
than the visible file set. Arbitrary historical clones need a pin handoff
that remains safe when garbage collection lists markers across multiple
pages while the source is being removed.
