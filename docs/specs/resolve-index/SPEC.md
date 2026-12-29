# `_resolve/index` answers what a name stands for

## Serves

The stock compatibility sweep (2026-12-02): OpenSearch Dashboards calls `GET /_resolve/index/{name}` while a user types an index pattern, and client tooling calls it to tell an index from an alias or a data stream. It answered 404, so creating an index pattern in Dashboards found nothing.

## Change

- `oss-node` gains `resolve_route`: `GET /_resolve/index/{index}` answers stock's body from the descriptors: `indices` (each with `name`, `attributes: ["open"]`, its `aliases` when it has any and the `data_stream` it backs when it backs one), `aliases` (each with `name` and its `indices`) and `data_streams` (each with `name`, `backing_indices` and `timestamp_field`), every list sorted by name, as `ResolveIndexAction` sorts them.
- An index's aliases come from its `aliased_by` hints, each checked against the alias's own record, so a hint left by an alias that no longer names the index is dropped. An alias is read once a request, however many indices name it, and an alias asked for by name is read once.
- The name is read as `_cat/indices` reads it: a name, a comma list (at most 100), or a pattern with one trailing `*`, matched by one capped listing of the names each; the patterns of one request share one cap of 100 matches, past which 400 `too_many_indices` (a tenth of `_cat/indices`'s 1,000, since each match is a GET and Dashboards sends a pattern on every keystroke; a short prefix over a large tenant is refused and the next keystroke narrows it). `*` and `_all` are the empty prefix. A name that does not exist, or that no index can have (`Upper`, `{x*`), is skipped, as stock's `ResolveIndexAction` skips a name its lookup does not find; a request that finds nothing answers empty lists.
- `expand_wildcards` is parsed as stock parses it; `open` or `all` lets a pattern match, and `closed`, `hidden` or `none` alone match nothing, as there is no closed index. Names asked for answer either way.
- Refused before any store request: any other wildcard (400, `_cat/indices`'s words), an exclusion `-name` (400), a remote cluster's `cluster:name` (501), an unknown parameter or `expand_wildcards` value (400).
- With security on, the route is `all_access`, as `_cat/indices` is.

Decided by two design reviews and a tie-break: serve names, aliases, streams, lists and trailing-`*` patterns as `_cat/indices` does (both reviews); `*` and `_all` as the empty prefix and other wildcards refused with `_cat`'s message (tie-break, 2 of 3). No switch: the old behaviour was a 404, and a pattern costs a listing only when it is asked for.

Checked against the owner's rule that wildcard index patterns stay refused and aliases are used instead, and that a LIST is priced like a PUT, by two further independent reviews: both found the rule covers search and data targets, where a pattern would put a LIST on every query and an alias serves instead, while `_resolve/index` is a name lookup like `_cat/indices` and `_list/indices`, which already serve a trailing-`*` prefix, and an alias cannot stand in because the user is typing to learn what names exist. Both set conditions on the cost of each call, which the GETs dominate, not the LIST: the match cap is 100 rather than 1,000 and a budget row pins a pattern's requests. The route stays `all_access`, as `_cat/indices` is; no rate limit, as each call is bounded and runs only while someone types.

## Acceptance criteria

- AC-1: an index, a plain alias and a data stream each answer stock's shape, an index carrying its checked aliases and its data stream, a stream its `timestamp_field`.
- AC-2: a comma list and a `prefix*` pattern answer each name once, every list sorted; `*` and `_all` answer every name; a pattern matching nothing answers empty lists; the patterns of one request share one cap of 100 matches; `expand_wildcards=closed` drops the pattern's names and keeps the named ones; a hint naming an index leaves that index answered.
- AC-3: a missing name and a name no index can have are skipped and the rest answered; a leading or inner wildcard, `?`, an exclusion, a remote name, an unknown parameter or `expand_wildcards` value and more than 100 names are refused with no store request.
- AC-4: a name, an alias's included, costs one descriptor GET and each alias an index's hints name one more, an alias read once a request; a pattern adds one LIST.

## Tests

`crates/node/tests/it/resolve_index.rs` over a real server socket and the emulator, with the store metered.

## S3 request budget

One descriptor GET for each name asked or matched, plus one for each distinct alias an index's hints name, plus one LIST for each pattern. The patterns share one cap of 100 names, so a request costs at most 100 names' GETs plus 100 matches' GETs, each with its aliases (the row `resolve.pattern.requests` in docs/request-budgets.md pins one case); a pattern past what is left of the cap is refused after its listing reads at most the names left plus one, to tell live names from deleted ones, and before any name is resolved. Only on call; nothing runs while no one asks. CPU: one JSON body over at most 200 entries.

## Risks

A pattern Dashboards sends with an inner wildcard (`*logs*`) is refused, as `_cat/indices` refuses it; aliases are the way to name a group. The wizard can save an index pattern such as `logs-*` that `_search` then refuses: save an alias or a concrete name as the pattern. This route is the one place outside `_cat` and `_list` that a pattern is served, and it is no precedent for search. Hidden and closed indices do not exist here, so `attributes` is always `["open"]`.
