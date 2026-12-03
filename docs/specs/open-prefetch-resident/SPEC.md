# Open prefetch skips files the disk tier holds

## Serves

[reader-open-prefetch](../reader-open-prefetch/SPEC.md) and [node-open-prefetch](../node-open-prefetch/SPEC.md). A reopen after a commit push re-read every small or pinned file of the commit from the object store in the open prefetch, whether or not the page cache's disk tier already held it. Measured in a four-segment index on the emulator (provisional): a warm reopen cost 15 requests. This is the cheaper half of [commit-push-inline-blocks](../commit-push-inline-blocks/SPEC.md), chosen after two independent reviews: it needs no wire change, no retained bytes and no writer work.

## Change

- lucene-rust `CachedBlobDirectory::is_resident(name)`: whether the disk tier holds every page of a file read without a decoder, under the key a read would compute now.
- `oss-reader`: `open_located_with` builds the directory first, then plans the prefetch without the files `is_resident` accepts (`prefetch::plan_skipping`), when `OpenPrefetch::skip_resident` is set.
- `oss-node`: setting `serverless.reader.open_prefetch.skip_resident` (node scope, resolved from the cluster register, else the node, default true).

A file evicted between the plan and the engine's read is fetched by the engine then (one more round, still correct). A node without a disk tier holds nothing, so nothing is skipped. A file read through a decoder (encrypted) is never resident and is prefetched as before.

## Acceptance criteria

- AC-1: with `skip_resident` on, a reopen over a disk tier that holds the commit's files makes fewer requests than with it off, and reads the same documents.
- AC-2: with it off, the plan and the requests are what they were.
- AC-3: the node setting defaults to true, follows the node layer and the cluster register, and a newer register is read.
- AC-4: `is_resident` is true only when every page of the file is held under the current key and length, never fetches and never counts a hit.

## S3 request budget

GET: down by one ranged read per old blob on every reopen over a warm tier; no PUT, LIST or HEAD. Memory: none retained. CPU: a peek per page of each candidate file per open.

## Switch

`serverless.reader.open_prefetch.skip_resident`, default true: the measurement wins where there is a disk tier and changes nothing where there is none.
