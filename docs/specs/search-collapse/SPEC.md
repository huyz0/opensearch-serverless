# `_search` `collapse`

## Serves

`collapse` on the refusal list of `docs/compatibility.md`. Stock keeps the best hit of each distinct value of one keyword or number field (`CollapsingTopDocsCollector`, a first-pass grouping collector) and adds the field's value to each hit's `fields`.

## Change

- `collapse` parses as `{"field": f}` with `max_concurrent_group_searches` (a positive int, accepted and unused: the expansion below runs its group searches one after another on the shard) and `inner_hits`, one object or an array of them (`ExpandSearchPhase`).
- The shard collects candidate hits in the search's order (score, or its `sort`), reads each hit's collapse value from doc values, and keeps the first hit of each distinct value, a document without a value being one group of its own. The groups are in the order of their best hit, `from` is dropped after, and `size` of them answer. `hits.total` still counts matching documents, as stock does.
- The candidate window starts at four times `from + size` and grows by four while groups are missing and matches remain, to at most 100,000 candidates; a search needing more than that is 400 rather than unbounded work. A search that finds all its groups in the first window collects no more than it did before.
- Each hit's `fields` carries the collapse field, as `docvalue_fields` of it would.
- A keyword field or an integer or long field with doc values. A multi-valued field is 400 (stock fails on it too).
- Refused as stock does: an unmapped field ("no mapping found for `f` in order to collapse on"), a field of another type ("unknown type for collapse field `f`, only keywords and numbers are accepted"), a field without doc values ("cannot collapse on field `f` without `doc_values`"), `rescore` with it ("cannot use `collapse` in conjunction with `rescore`"), an empty field ("field name is null or empty"). Refused as not served: `search_after`, an index of several shards (the merge across shards would have to drop repeated values), and a date field.
- `inner_hits` expands each group: for each hit and each definition, in order, the shard runs the search's query with the group's value as a filter (`must_not` `exists` for the group without a value) and the search's `post_filter`, with the definition's `from`, `size` (default 3), `sort` and `_source: false`, and writes the hits under `inner_hits.<name>` as stock's group search writes them: `_index`, `_id`, `_score` (null when sorted without `_score`; 0 when the search has no `query`, whose group search is then its filter alone), the whole `_source` and `sort`, and a total tracked to 10,000. Each group search runs on the shard the search already holds open, so it adds no object-store request on a warm shard; its CPU is one query run per group per definition, as stock's expansion. The inner hits' stored fields are announced in the search's one prefetch and read through the same buffers as the search's hits, and the search reserves each group's windows with its hits before it runs. Definitions are written in request order (stock's map order is a hash order).
- Refused for `inner_hits` as stock does: a collapse field that is not indexed ("cannot expand `inner_hits` for collapse field `f`, only indexed field can retrieve `inner_hits`"). Refused as not served: a definition without a `name` (stock writes a null key and fails), a repeated name (stock keeps the last), named queries in the search's `query` or `post_filter` (stock lists them on the group hits), a `from + size` above `index.max_inner_result_window`'s default of 100 (stock bounds a group search by `index.max_result_window`), more than 1,000 group searches (`size` times the definitions), the keys `parse_inner_hits` does not serve (`collapse`, `highlight`, `docvalue_fields`, `_source` filters and the like), and `inner_hits` of a nested query in the same search.
- No new setting: only a new accepted shape, with no measured downside.

## Acceptance criteria

- AC-1: collapsing on a keyword field answers one hit per value, the best of each, in the search's order, and `hits.total` counts every match.
- AC-2: `from` and `size` page the groups, not the documents.
- AC-3: a field sort orders the groups by their best hit under that sort, and the hit's `sort` and `fields` carry values.
- AC-4: collapsing on an integer field works the same, and a document without a value is one group.
- AC-5: each stock refusal above answers 400 with its message.
- AC-6: the candidate window grows by four each pass and stops at the cap, past which the search is refused rather than answered from a partial window.
- AC-7: a collapse adds no object-store request on a warm shard.
- AC-8: `inner_hits`, one object or an array, expands each group's hit with the documents of its group that the search's query and `post_filter` match, under each definition's name, paged by its `from` and `size`, ordered by its `sort`, with `_source` dropped by `_source: false`; each refusal above answers 400.
- AC-9: `inner_hits` add no object-store request on a warm shard.

## Tests

Unit: `crates/search/src/dsl/collapse_tests.rs`, `crates/search/src/search_collapse_inner_tests.rs`. Integration: `crates/node/tests/it/collapse.rs`, `crates/node/tests/it/collapse_written.rs`.

## S3 request budget

None added: doc values are read as for any scored search, and each group search runs over the segments the search holds open; the inner hits' stored documents join the search's one prefetch.
