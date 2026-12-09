# Highlight: highlight_query, tags_schema, force_source

## Serves

Stock-compat report B-2 (first part). Search UIs mark a hit with a different query from the one that found it (`highlight_query`), and Dashboards-era clients send `tags_schema: "styled"` and `force_source`; all three were refused 400 "not supported by this node yet".

## Change

- `highlight_query` on the `highlight` or on a field (the field's wins) takes the matches of that field from the given query in place of the search's query, as `HighlightPhase` does. The query is parsed as any query, built as the search's is (templates, aliases, nested skipped) and held per field.
- `tags_schema` (`default` or `styled`, on the `highlight` only, as `HighlightBuilder` declares it) sets the tags where it is read, so a later `pre_tags` or `post_tags` wins and an earlier one does not: `styled` marks with `<em class="hlt1">` and `</em>` (the unified highlighter uses the first of the tags), `default` with `<em>`. Another value is refused.
- `force_source` (a boolean, on either level) is read and changes nothing: every highlight is made from the stored source.
- **Not changed, still refused:** a `highlight_query` holding a join (`has_child`, `has_parent`, resolved against the shard's segments) or a query the highlighters cannot mark (`combined_fields`, `intervals`, as for the search's own query); `fragmenter`, `highlight_filter`, `boundary_chars`, `boundary_max_scan`, `boundary_scanner_locale`, `matched_fields`, `max_analyzer_offset`, `phrase_limit`, `options`, `fragment_offset`; the `plain` and `fvh` types.
- **Differs:** a `highlight_query` that parses but cannot be built is refused only when the search has a hit to highlight (stock fails the request before searching); one inherited by several fields is built once; a `highlight_query` in a `top_hits` highlight is refused 400. An unknown `tags_schema` fails as `Unknown tag schema [x]` wrapped `[highlight] failed to parse field [tags_schema]`.
- The error of a malformed `highlight_query` is wrapped `[highlight] failed to parse field [highlight_query]` (`[highlight_field]` on a field, itself wrapped as a field of `fields`); the wrapper text is read from `ObjectParser`, not recorded from a stock node.

No switch: it only serves what was refused.

## Acceptance criteria

- AC-1: a `highlight_query` on the highlight marks its matches in place of the search query's; a field's own beats the highlight's; a field with none keeps the highlight's.
- AC-2: a malformed `highlight_query` fails the search with 400 naming `highlight_query`.
- AC-3: `tags_schema: styled` marks with the first styled tag; it and `pre_tags` take the last one read; `force_source` is read and changes nothing; a bad value of either is refused.

## Test plan

`crates/reader/src/fetch/highlight_parse_tests.rs` (AC-3), `crates/node/tests/server/boot_highlight_query.rs` (AC-1 to AC-3 end to end).

## S3 request budget

None: the query is built once from the request and the hit's source is already read.

## CPU and memory

One extra query build a distinct `highlight_query` a search, bounded by the body's recording; one engine highlighter a field as before.
