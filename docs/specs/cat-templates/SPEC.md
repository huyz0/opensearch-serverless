# Legacy template gets and `_cat/templates`

## Serves

Clients and Dashboards probe templates with `GET /_template/{name}` (the legacy API) and `GET /_cat/templates`. Both answered 400 "no handler found", which a client reads as a broken cluster rather than "no templates".

## Change

- **`GET|HEAD /_template` and `/_template/{name}`.** This node stores no legacy templates, so these answer what stock answers when none are stored: `{}`, with 200 when no name was given and 404 when one was (a pattern included). HEAD answers the same statuses with no body. The routes are always registered and make no store request. `PUT /_template` is still not served: composable templates are `_index_template`.
- **`GET /_cat/templates` and `/_cat/templates/{name}`.** These draw a row for each composable index template, as stock draws them after the legacy ones:
  - columns `name`, `index_patterns` (`[a, b]`), `order` (the priority, 0 when unset), `version` (empty when unset) and `composed_of` (`[a, b]`);
  - stock's aliases (`n`, `t`, `o`, `p`, `v`, `c`);
  - `h`, `s`, `v` and `format`;
  - the name as a `*` pattern (`Regex.simpleMatch`).

  The rows come from the template set's cached snapshot, the one `GET /_index_template` reads. With index templates off, the table has no rows.

## Acceptance criteria

- AC-1: `GET /_template` answers 200 `{}`. `GET /_template/{name}` (a name or a pattern, `local` taken) answers 404 `{}`. `HEAD` answers the same statuses with no body.
- AC-2: `GET /_cat/templates?v&s=name` draws each index template's name, patterns, priority (0 unset), version and component templates, as stock's text table does. `GET /_cat/templates/{pattern}?format=json&h=n,t` filters by the pattern and keys the JSON by the columns asked for.
- AC-3: With index templates off, `GET /_cat/templates` answers 200 with no rows.

## S3 request budget

- **The legacy gets:** none.
- **`_cat/templates`:** what `GET /_index_template` costs. That is the set's snapshot, no request while its cache is current, and no LIST.

## Switch

None. Both turn a "no handler" into stock's answer and add no request to any other route.

## Tests

`crates/node/tests/server/boot_cat_templates.rs`, on a booted node.
