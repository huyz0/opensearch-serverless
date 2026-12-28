# A replica count above 0 is accepted and ignored

## Serves

Stock-client compatibility sweep, REST gap G-60. Logstash, Beats, many client templates and setup scripts send `number_of_replicas: 1` (stock's own default is 1), and every one of those creates or templates answered 501. Compat versus scale: accepting costs nothing at any scale, so compatibility wins; the object store, not a copy count, is the durability.

## Change

- `index.number_of_replicas` is checked as stock reads it (a whole number from 0, else 400 `illegal_argument_exception`) and, above 0, accepted at create, in a composable or component template, and on `PUT /{index}/_settings` (which the ISM `replica_count` action also uses). Nothing is stored or acted on: `GET /{index}/_settings` and `_cat/indices` still say 0 and health stays green, since the index has no unassigned copy.
- The switch `serverless.indices.replicas.accept` (dynamic cluster setting, default `true`) turns the old 501 back on for an operator who wants it. It is process-wide in `oss_coordinator::indices::replicas`, set from the cluster register as the plugin switches are.
- Decided by two independent reviews, both for "accept, default on, switchable" (accept-only without a switch and refuse-by-default were the rejected alternatives).
- Not changed: `Warning` header on an ignored count (a later change), `wait_for_active_shards`, shard counts.

## Acceptance criteria

- AC-1: with the switch on (the default), a create, a template and a `_settings` update with a count above 0 are accepted; `many` and `-1` are 400.
- AC-2: with the switch off, the same three are 501 `unsupported_setting` naming `number_of_replicas`, and 0 is accepted.
- AC-3: through REST, a create with `number_of_replicas: 1` answers 200, a `_settings` update with 3 answers 200 and `-1` answers 400.

## Test plan

`crates/coordinator/tests/it/replicas_switch.rs` (own binary, the switch is process-wide) holds AC-1 and AC-2 over the three entry points; `crates/coordinator/src/indices/replicas.rs` holds the grammar; `crates/node/tests/server/settings_route.rs` holds AC-3.

## S3 request budget

Unchanged: the count is read from the request body and dropped; no request, no stored byte, no timer.

## Switch

`serverless.indices.replicas.accept`, default `true`, dynamic. No measured downside: nothing is stored or run.

## Risks

- A client that sends 1 and reads back 0 sees a mismatch; durability is not at stake, and `docs/compatibility.md` records it.
