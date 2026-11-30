# The read path

## Requirements this page answers

- **R5:** a write should be searchable before a segment exists, and a search should not wait through a chain of dependent fetches.
- **R1:** opening and searching must not add requests that scale with indices or time.
- **R4:** one tenant's search must not take another's memory or starve its worker.

## Opening a shard costs two GETs

A reader finds a shard's latest published commit without a LIST, a HEAD or a write: it reads two registers (the descriptor and the commit), then makes ranged GETs into the segment blobs for the files the query reads (invariant I-18, pinned by `the_commit_is_found_with_two_gets_and_no_list`). Names are derived, never discovered.

On a cold open, the files the engine reads whole are fetched together in one round (`serverless.reader.open_prefetch.enabled`, on by default), so open depth does not grow with the number of files.

```mermaid
flowchart TD
    Q[search request] --> G{search slot free?}
    G -- no, wait in bounded queue --> G
    G -- yes --> O[open shard: 2 register GETs]
    O --> P[query announces the ranges it will read]
    P --> F[page cache: one merged, parallel batch of ranged GETs]
    F --> E[engine decodes memory]
    E --> M[merge commit segments + overlay segment]
    M --> R[shard result to coordinator]
    R --> X[coordinator reduces and answers]
```

## Round trips, not just requests

A query is run against memory the page cache has filled. It announces the ranges it will need first (`will_need`), and the cache fetches them as one merged batch: fan-out within a round is free, depth is not. Every call sent together shares a round; a call sent after another's answer is the next. [Request budgets](../../request-budgets.md) tracks round trips as its own column, so a saving in depth is recorded and held, not lost.

## Freshness: the tail overlay

A reader serves a published commit, so a write would be searchable only after its writer publishes: a refresh interval at the soonest, and every publish costs PUTs. The overlay closes that gap without a request on the search path.

```mermaid
flowchart LR
    W[writer pushes acknowledged records<br/>node to node] --> H[reader holds them in memory]
    H --> B[background build: one small in-memory segment]
    B --> S[searcher: commit segments + overlay segment]
    C[published commit] --> S
    S --> D[documents the overlay replaces<br/>are masked in the commit's segments]
```

How it is made safe:

- **One overlay segment per open shard, beside the commit's segments.** Aggregations, top hits and fetch see it through the same segment list, so no query path is special-cased. Scoring sums document frequency across commit and overlay so ranking matches one index.
- **Only the latest version of each document id.** An operation at or below the commit's checkpoint, or older than the commit's copy, is dropped; a deletion is a mask, not a document. The commit's files are never rewritten; a sparse set of up to 10,000 document numbers a segment hides the commit documents the overlay replaces.
- **Built in the background, never by a search.** A search uses the newest *finished* overlay even while a rebuild runs. The guarantee is therefore "never older than the commit, as fresh as the last finished build", not read-your-writes.
- **Bounded and charged.** At most 100,000 held records and 16 MiB a shard; held records and every live overlay are reserved from the open-indexes pool before they are built. A refused reservation leaves the reader on its commit, never a failed search. A record the overlay cannot take marks the shard `refusing` until a newer commit.
- **Dropped when it cannot be trusted.** When the commit passes the held records, or the writer's grant lapses, the search serves the commit alone.

The overlay is on by default (`serverless.search.tail_overlay.enabled`, overridable per index). The alternative, waiting for a publish, trades freshness for requests; the overlay keeps both by adding memory (charged and bounded) instead of requests.

## Keeping readers fair

A fixed pool of blocking workers serves requests, so a tenant with many concurrent searches could hold every worker while a quiet tenant queues. **Search slots** are a gate that decides who goes first under pressure, with a fair share, a wait and a queue size per node, all settings. It does not bound memory (a search that runs still reserves from the query pool and gets a 429 if that fails). It is off unless `OSS_SEARCH_SLOTS` is set, and the reasoning for tenant levels is in [Growth and failure](growth-and-failure.md).

## A reader that joins

A new reader takes about 1/n of every shard's first rank the moment it says `search`, with an empty cache, so its first searches read cold. Two mechanisms soften that, both off the request path:

- **A slow start.** The joiner's lease carries when it began advertising `search` and its own estimate of how warm it is (a window of at least 20 searches that averaged two or fewer store GETs a search raises it a step). Every node computes the ramp, so they all agree on how much of a shard to give it. Defaults: not fully ramped before 30 s, fully ramped by 300 s (`serverless.search.reader_ramp.*`). It is on by default because its measurement showed peers' p99 within 5%, fewer store block reads and no added requests.
- **Warm copy** (off unless the node has a disk cache tier): a joiner asks the readers that serve its shards for their hottest pages and copies them over the cluster transport; a peer serves only pages it holds, so it makes no store request on a joiner's behalf.

## Trade-offs accepted

| Choice | Gains | Pays |
|---|---|---|
| Overlay beside the commit | Writes searchable without publishing, no request | Memory (bounded, charged), a background build, not read-your-writes |
| Announce ranges, batch fetches | Request count and depth independent of pages touched | The page cache must hold what a query announced |
| Search slots | Fair share under pressure | A bounded wait; a gate that is off by default |
| Slow start for joiners | A joiner is not sent cold traffic all at once | A joiner takes its full share only after up to the ramp duration |
