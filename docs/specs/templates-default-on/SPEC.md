# Index templates are on by default

## Serves

Stock-client compatibility sweep, gap G-20 (headline finding 3). Logstash, Beats and opensearch-py setup scripts install index templates on first connect; with templates off, those calls answered 400 "no handler". [boot-templates-ingest](../boot-templates-ingest/SPEC.md) held them off until "a measurement of the cost shows it negligible, in a change of its own": this is that change, for templates.

## Change

- `OSS_INDEX_TEMPLATES` defaults to `true` at boot; `false` turns the routes and the create-time inheritance off as before.
- Library-level `assemble::Config::new` keeps templates off, so assembled-node tests keep their request counts; only the booted node's default moves.
- Measured on the in-process emulator with nothing stored: a create costs one marker GET more. No LIST, no timer, no memory reservation; an idle node and idle indices make no request.
- **Ingest pipelines stay off by default**, and the measurement says why: with `OSS_INGEST_PIPELINES=true` every write that is not a delete reserves the run's two buffers (twice `pit_buffer_bytes`, about 3.4 MiB) from the request-body pool for its whole request, whether or not it names a pipeline (an index's default or final pipeline may run), so 64 concurrent small writes wanted 207 MB against a 204.7 MB pool and answered 429 (`boot_write_concurrency` with the switch on). That is a measured downside on every write, not only on pipeline users. Turning them on by default needs the reservation made lazy (reserve only when the request names a pipeline or the target index has a default or final one); a later change.
- Decided by two independent reviews that both said yes to default-on for templates and pipelines on the cost figures alone; the reservation above was found by the existing concurrency tests after the reviews, and changed the pipelines half of the decision.
- Not changed: legacy `PUT _template`, the ingest processor list and `_simulate verbose`, each a gap of its own.

## Acceptance criteria

- AC-1: a create with templates on and none stored costs exactly one request more than with them off (budget `index.create.templates.requests`), and lists nothing.
- AC-2: a booted node given no variable serves the template routes and not the pipeline routes.
- AC-3: `OSS_INDEX_TEMPLATES=false` turns only the template routes off; a value that is no boolean is refused.

## Test plan

`crates/node/tests/server/templates_default_cost.rs` (AC-1), `crates/node/tests/server/boot_templates_ingest.rs` (AC-2, AC-3 over a booted node) and `crates/node/src/boot/config/authoring.rs` (AC-3, the reads).

## S3 request budget

Create: +1 GET (marker), once per create, which already costs the descriptor's conditional create and the hint swap. No LIST, no PUT, nothing per index or over time. Compat versus scale: a create is once per index, so one GET in tens of requests over its life is negligible at 10M tenants.

## Switch

The existing variable, now default on. Measured downside: the one GET on a create, only.

## Risks

- A deployment that creates indices at a very high rate pays one GET each; `OSS_INDEX_TEMPLATES=false` removes it.
- Template sets are deployment-wide and the routes are admin-only under security (`security_authz_all_access.rs`); a set over 8 MiB (`DEFAULT_DOC_CACHE_BYTES`) is read through every time, which the set's own document limits bound.
