# ISM close and open as read and write blocks

The index state management actions `close` and `open` make an index unreadable and unwritable, and lift that. They are served as the settings `index.blocks.read` and `index.blocks.write`, set and lifted in one settings write. Stock answers `index_closed_exception` (400) from a closed index and frees its resources; here the answer is 403 `cluster_block_exception`, `_cat/indices` still says `open`, and nothing is freed. [ADR 0205](../../adr/0205-a-held-shard-rechecks-its-descriptor-so-a-read-block-takes-effect.md) records the design, chosen after two independent reviews.

The read block was checked only when a reader opened a shard, so a shard already held open kept answering, and get and mget by id never read it. Both are closed here, which also makes a hand-set `index.blocks.read` take effect.

## Acceptance criteria

- AC-1: a shard a reader holds open answers 403 `cluster_block_exception` (the read-block reason, the index named) once the recheck interval has passed since its last check and its index sets `index.blocks.read`; the shard is let go, and lifting the block lets the next search open it afresh.
- AC-2: inside the interval a held shard answers as before and the search makes no store request.
- AC-3: with `serverless.search.read_block_recheck_millis` at 0 a held shard is never rechecked (the old behaviour).
- AC-4: an unblocked held shard whose interval is up costs the one search that finds it due exactly one GET (the descriptor), and no other request kind.
- AC-5: `GET /{index}/_doc/{id}` and each item of `_mget` naming an index that sets `index.blocks.read` answer 403 `cluster_block_exception` (per item in `_mget`); other items are answered.
- AC-6: the ISM `close` action sets `index.blocks.read` and `index.blocks.write` true in one descriptor swap and `open` sets both false; a backend that cannot do it fails the step.
- AC-7: a policy may carry `close` and `open` (no keys) while `serverless.ism.actions.close_open` is on; off, they are refused at put naming the setting; a key in either is 400.

## Settings

- `serverless.search.read_block_recheck_millis`, default 30000 (provisional, not measured on a loaded node), 0 to 3,600,000, dynamic: how long a held shard answers before a search rechecks the descriptor. Measured downside: one GET per held shard per interval that a search finds it due, so it is a setting (0 off); an idle shard makes none.
- `serverless.ism.actions.close_open`, default on, dynamic: whether a policy may carry the two actions.

## Differences from stock

- The error is 403 `cluster_block_exception`, not `index_closed_exception`; `_cat/indices` and `_cluster/state` show the index open with the blocks in its settings.
- Memory held by the shards is not freed by `close`; a held shard is let go on the first search after the interval.
- A Rust reader stops answering within the interval; a Java shell reader keeps serving a shard it holds open until it opens it again (no format changed, ADR 0205).
- `open` lifts both blocks, so a `read_only` block set earlier is lifted too.
- `POST /{index}/_close` and `_open` are not served.

## S3 request budget

One descriptor GET a held shard per interval, made by the search that finds it due. None while idle, and none inside the interval.
