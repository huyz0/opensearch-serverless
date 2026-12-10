# 0205: A held shard rechecks its descriptor, so a read block takes effect

**Status:** Accepted after two independent reviews (2026-12-10), briefed with the code and four candidate designs and not the conclusion. Both refused the tail-grant field and the hint as the mechanism and chose a descriptor recheck by the searches that already touch a held shard.

## Context

`index.blocks.read` was read when a reader opened a shard (`meta_of`). A shard held open is kept until it is the least recently searched, and a search of it never read the descriptor again, so a block set later did not stop it answering. Get and mget by id never read the block. The ISM `close` and `open` actions need the blocks to take effect.

## Decision

- A search that finds a held shard whose last descriptor check is older than `serverless.search.read_block_recheck_millis` (default 30 s, 0 off, dynamic) reads the index's descriptor, as an open does. A read block, a deleted index or a restore lets the shard go and answers as the open would; any other result, including a failed read, serves the shard and leaves the next due search to ask again. One search of those that find it due makes the read.
- Cost: one GET per held shard per interval that a search finds it due. An idle shard makes none, and nothing scales with the number of indexes. The default is provisional, not measured on a loaded node; it is a setting because the downside (a GET per searched held shard per interval) is measured only by arithmetic.
- Get and mget read `index.blocks.read` from the descriptor they already resolve (`IndexInfo.read_block`) and answer 403 `cluster_block_exception`, per item in mget. Count rides the search open.
- ISM `close` and `open` set and lift `index.blocks.read` and `index.blocks.write` in one swap.

## Refused

- A field in the tail fetch response, by which the writer refuses a grant: the response is the Java shell's wire form and under freeze, an index with no writer sends nothing, a grant lasts 600 ms and is renewed only by a search, and a Java reader would stay open to it.
- A meta hint after the change: advisory, so a missed hint leaves the shard serving for good.
- A re-read of every held shard on a timer: a request per held shard per elapsed time.

## Consequences

- A Rust reader stops within the interval of the last check. A Java shell reader keeps serving a shard it holds open until it opens it again: a mixed fleet is only as closed as its slowest reader. No format changed.
- `close` does not free memory and does not change `_cat/indices`; the answer is 403, not stock's 400 `index_closed_exception`.
- A reader node's descriptor GET on a held shard is new traffic for an index searched continuously: 2 per minute at the default.
