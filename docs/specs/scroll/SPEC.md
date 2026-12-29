# Scroll over a point in time

## Serves

Stock compatibility for the clients that page with `scroll` (the Python `helpers.scan`, Logstash's input, reindex tools): `?scroll=` on `/{index}/_search`, `GET|POST /_search/scroll` and `DELETE /_search/scroll`, in the shape `RestSearchAction`, `RestSearchScrollAction` and `RestClearScrollAction` take at OpenSearch 3.10.0. Built on the point-in-time views ([node-pit-route](../node-pit-route/SPEC.md), [reader-search-pit](../reader-search-pit/SPEC.md)).

## Change

- `/{index}/_search?scroll=<time>` freezes the index as a view living `<time>` (at most 1h), counts the matches of every shard of the view, and answers the first page with `_scroll_id` first and the total.
- The scroll id is URL-safe base64 of the view's id, the shard ordinal, the last `_seq_no` returned on that shard, the total, the keep-alive, the page size, the instant `now` means and the search body (at most 16 KiB). A new k-NN scroll uses version 2 and carries the captured index effort, including an unset value. Other scrolls still use version 1. No node keeps a scroll. An upgraded node serves either version, and earlier nodes serve version 1.
- The page size is the URL's `size`, else the body's, else 10.
- A page reads one frozen shard in `_seq_no` order after the id's cursor; a shard with nothing left gives way to the next, so a page is empty only once every shard is read. A short page moves the next to the next shard.
- Each page re-reads the body, scopes the caller against the view's index, checks the body against field-level security and narrows it by document-level security, as a search of that index does; a field hidden or masked from the caller refuses the scroll. Each page takes a search slot of the index, as a search does.
- The view's deadline moves to now plus the keep-alive only when less than half of the keep-alive is left.
- `DELETE /_search/scroll` (body `scroll_id` a string or an array, or `/{scroll_id}` comma-separated) releases the views and answers `{"succeeded":true,"num_freed":N}`, 404 when none was live.
- **Refused** (400): a scroll of no index, of several or a pattern; URL parameters that shape the search (`q`, `sort`, `_source`, `from`, `routing` and the rest: put them in the body); `from`, aggregations, `search_after`, `pit`, `collapse`, `rescore`, `terminate_after`, a search pipeline, or a sort other than `_doc` in the body; an index with a default search pipeline; a body over 16 KiB; a keep-alive over 1h; text that is no scroll id (`Cannot parse scroll id`). **501:** `DELETE /_search/scroll/_all` (no node keeps a list of scrolls).
- **Differs:** hits come in `_seq_no` order a shard at a time, and their `sort` holds the `_seq_no`; the scroll id changes every page (use the latest, as stock's docs say); `_shards` counts one; an alias is refused as a point in time refuses it; continuing a scroll needs the all-access role, as searching a point in time does.

## Acceptance criteria

- AC-1: a scroll of a view of two shards, one hit a page, returns every match of each shard exactly once, then an empty page, and every page reports the total counted on the first.
- AC-2: a next page that names a released or expired view is 404 `search_context_missing_exception`; a clear frees the view and answers `num_freed`, a second clear of it is 404 with `num_freed` 0.
- AC-3: the refusals listed under Change answer 400 (501 for `_all`) and freeze nothing.
- AC-4: a page read with more than half its keep-alive left writes no blob; one read later moves the deadline with one conditional PUT. A next page whose shards are open makes exactly one request, the GET of the view's record.
- AC-5: a scroll id round-trips its state, including the effort when captured. Existing version-1 ids remain readable. Malformed, truncated, extended and unknown-version ids are refused.
- AC-6: `write_response_with` names the scroll first as `_scroll_id`, as it names a view as `pit_id`.
- AC-7: the point-in-time service freezes an index and releases views for a scroll, the release told to what holds the view open.
- AC-8: every page of a scroll by a caller under document-level security is scoped against the view's index and narrowed by its query; the body's `size` is the page size when the URL has none.

## Test plan

`crates/node/tests/it/scroll.rs` (AC-1 to AC-4 and AC-8, over the emulator with a view made as capture makes one), `crates/node/src/search_scroll_id.rs` (AC-5), `crates/search/src/response_hits_tests.rs` (AC-6), `crates/node/tests/it/pit_route.rs` (AC-7).

## S3 request budget

- First page: the capture (as a create of a point in time: about 7 requests plus one GET a shard), then each shard's frozen commit opened once on this node (as a search of the view).
- A next page: one GET of the view's record; one conditional PUT only when less than half the keep-alive is left; no request for a shard already open; a shard's open on a node that has not read it.
- A clear: one GET and one delete a view.
- No request scales with documents or pages; the scroll writes nothing a page.

## CPU

The first page counts every shard once (a search of size 0), opening the shards one after another; a page whose shards have nothing left opens each in turn. Both are a chain only on a node that has not opened the view's shards. Each page is a `_seq_no`-sorted search after a cursor on one shard, parsing a body of at most 16 KiB.

## Risks

- A document without `_seq_no` doc values fails the page with a 500 rather than being skipped; every document this engine writes has one.
- Refusal wording follows the Java source, not a recorded OpenSearch.
