# Spec: alerting comments

Compat gap: `POST|PUT|DELETE /_plugins/_alerting/comments…` and `POST|GET /comments/_search` answered 404. Behaviour recorded from the stock 3.10.0 plugin in `fixtures/stock-plugins/alerting-comments.json` (recorder `alerting_comments.py`). The legacy `/_opendistro/_alerting` prefix has no comment routes in stock either.

## Decision

A comment is an entry of the `comments` array in the alert set of the monitor (or workflow) its alert belongs to: the register that already holds the alerts, so no new register, blob or format. Alert and comment ids now lead with the owning monitor's (or workflow's) id (`<owner>.<random>`), so an id names its set without a scan. Alternatives: a comments register per tenant (a second read and a second swap per comment, one hot register for the whole tenant), and a scan of every monitor's set to resolve an alert id (up to 1,000 reads per comment). Two independent reviews agreed on the in-set design.

Cost: create, update and delete are one read and one swap of one set. A search that pins `entity_id` with `term` or `terms` reads those alerts' sets; any other search reads every monitor's set (at most 1,000, as the alert listing does), and no LIST. Nothing per elapsed time.

## Acceptance criteria

- AC-1: `POST /comments/{alertId}` stores a comment on an open alert and answers 201 with `_id`, `_seq_no`, `_primary_term` and the `comment`; missing or empty `content` is 400 "Missing comment content"; an unknown alert is 404 "Alert not found".
- AC-2: `PUT /comments/{id}` replaces the content and `last_updated_time` (400 without content, 404 "Comment not found").
- AC-3: `DELETE /comments/{id}` removes it and answers `{_id}`; a repeat is 404.
- AC-4: a search naming over 1,000 alerts is 400; `POST|GET /comments/_search` filters with the query DSL of the monitor search, sorts, pages (`from`, `size`, window 10,000) and answers the plugin's hit shape; comments equal on every sort key keep creation order, later-made first under a descending sort; a request without a body is 400 `parse_exception`.
- AC-5: a run, an acknowledge or a checkpoint write keeps the set's comments.
- AC-6: a set holds at most 200 comments and 128 KiB of stored comments (429 past either, on create and update), a comment at most 4 KiB, so comments never crowd alert writes out of the set's bound.
- AC-7: the stock recording replays with only the listed gaps (none).

## Gaps

- An alert created before this change has an id that does not lead with its monitor id: comments on it answer "Alert not found".
- A comment stays with its monitor's set after its alert completes; the plugin's history index keeps it likewise, and a deleted monitor's comments go with its set.
- `user` is always null (no security principal is recorded).
