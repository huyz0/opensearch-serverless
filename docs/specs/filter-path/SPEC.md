# `filter_path` keeps only the named parts of a JSON answer, and a get filters `_source`

## Serves

The stock compatibility sweep (2026-12-02): Dashboards, Logstash, Beats and scripts send `filter_path` to cut an answer down, and opensearch-py and opensearch-js pass it through on every call. It was refused as an unrecognized parameter on every route but two.

## Change

- `oss-rest` takes `filter_path` on every route, as it takes `pretty`, `human` and `error_trace`, and applies it to every JSON answer that is not an error, as `FilterPath` and `FilterPathBasedFilter` do in stock: a comma-separated list of dotted paths, each segment a name or a glob with `*`, and `**` for any number of levels; a path starting with `-` excludes. A value is kept when an include ends on it (or there are none) and no exclude does. Arrays are looked through. An object or array left with nothing in it is dropped, unless it was kept whole and only excludes emptied it; an answer with nothing left is `{}`, or `[]` for an array.
- The answer streams through the filter token by token, over the tokenizer the request bodies use. It is never held whole: the state is one frame for each nesting level and the paths still alive at it. A filtered answer goes out chunked, since its length is known only once it is written.
- An error answer is not filtered, as stock builds errors without the filter. A text answer (`_cat` without `format=json`) and a `HEAD` answer are not filtered either.
- More than 64 paths, or a path of more than 32 segments, is refused with 400.
- The same filter, public as `oss_rest::filter_path::Filter`, serves `_source`, `_source_includes` and `_source_excludes` on `GET /{index}/_doc/{id}` and `/{index}/_source/{id}`, as `FetchSourceContext.parseFromRestRequest` reads them: `_source` is `true`, `false` or a list of includes. It streams over the stored source, so it holds nothing beyond one frame a nesting level, where the search path's source filter builds a value tree.
- The helper types `response.rs` wrote with (reason phrases, the byte counter, the fixed-slice writer, the fixed string) move to `response_parts.rs` to keep `response.rs` under the size limit.

No switch: the old behaviour was a refusal. The filter costs nothing unless a request names it, and then about one tokenizer pass over the answer. It adds no store request.

## Acceptance criteria

- AC-1: a named path keeps its value whole and drops every other key, and several paths keep the union.
- AC-2: arrays are looked through, and a kept string keeps its escapes.
- AC-3: `*` within a segment and `**` across levels match as stock matches them, and `*` alone keeps the whole answer.
- AC-4: an answer with nothing kept is `{}` (or `[]` for an array), and an object or array element with nothing kept is dropped.
- AC-5: the filter gives the same bytes whatever the chunks it is fed in, and a string longer than one tokenizer piece streams through kept or skipped.
- AC-6: more than 64 paths or a path of more than 32 segments is refused; an empty `filter_path` is no filter; a truncated body is an error.
- AC-8: an exclude drops what it names, wins over an include, and leaves a kept object it emptied as `{}`.
- AC-9: a get with `_source=<list>`, `_source_includes` or `_source_excludes` answers its `_source` filtered by them, on the document and source APIs; `_source=false` leaves it out.
- AC-7: over a real server, `filter_path` is taken on any route and filters its JSON answer; an error answer and a text answer are left whole; an exclusion drops its keys.
- AC-10: a glob is matched in at most pattern x name steps, so a path of many `*` against a long key (20 stars, a 64 KiB name) answers at once rather than in time exponential in the stars.

## Tests

`crates/rest/src/filter_path_tests.rs` for the filter, fed at every chunk size from 1 to 7 and whole; `crates/node/tests/it/nodes_routes.rs` over a real server socket.

## S3 request budget

None: the filter runs on the answer's bytes.

## Risks

A body a handler writes that is not valid JSON under a JSON content type fails once a filter is named, where it went out unchecked before; the connection closes, as for any other write error.
