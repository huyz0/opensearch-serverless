# Index templates are on by default

## Serves

Stock-client compatibility sweep, gap G-20 (headline finding 3). Logstash, Beats and opensearch-py setup scripts install index templates on first connect; with templates off, those calls answered 400 "no handler". [boot-templates-ingest](../boot-templates-ingest/SPEC.md) held them off until "a measurement of the cost shows it negligible, in a change of its own": this is that change, for templates.

## Change

- `OSS_INDEX_TEMPLATES` defaults to `true` at boot; `false` turns the routes and the create-time inheritance off as before.
- Library-level `assemble::Config::new` keeps templates off, so assembled-node tests keep their request counts; only the booted node's default moves.
- Measured on the in-process emulator with nothing stored: a create costs one marker GET more. No LIST, no timer, no memory reservation; an idle node and idle indices make no request.
- **Ingest pipelines are on by default too**, once the per-write reservation is lazy. Before, with `OSS_INGEST_PIPELINES=true` every write that is not a delete reserved the run's marker and document buffers (at most 1.4 MiB) from the request-body pool for its whole request, so 64 concurrent small writes wanted 207 MB against a 204.7 MB pool and answered 429. Now the run reserves them from the request-body pool at its first read of the pipelines, which only a write that names a pipeline (or whose index has a default or final one) makes; a write that reads nothing holds nothing. A full pool fails that item with a 429 `rejected_execution_exception`, not a 500.
- Decided by two independent reviews that both said yes to default-on from the cost figures; the reservation found by the concurrency tests is what this change fixes, so both halves now land together.
- Not changed: legacy `PUT _template`, the ingest processor list and `_simulate verbose`, each a gap of its own.

## Acceptance criteria

- AC-1: a create with templates on and none stored costs exactly one request more than with them off (budget `index.create.templates.requests`), and lists nothing.
- AC-2: a booted node given no variable serves the template routes and the pipeline routes.
- AC-3: `OSS_INDEX_TEMPLATES=false` turns only the template routes off, `OSS_INGEST_PIPELINES=false` only the pipeline routes; a value that is no boolean is refused.
- AC-4: a bulk naming no pipeline costs no request more with pipelines on (budget `bulk.pipelines.unnamed.requests`); one naming a stored pipeline costs two (`bulk.pipelines.named.requests`), once a bulk; and a run holds the request pool only from its first read of the pipelines to its end, a full pool failing the item with a 429.

## Test plan

`crates/node/tests/server/templates_default_cost.rs` (AC-1, AC-4), `crates/node/src/ingest_run.rs` (AC-4 reservation), `crates/node/tests/server/boot_templates_ingest.rs` (AC-2, AC-3 over a booted node) and `crates/node/src/boot/config/authoring.rs` (AC-3, the reads).

## S3 request budget

Bulk or single write naming a pipeline: +2 GET (marker, document), once per request; one naming none: +0. Create: +1 GET (marker), once per create, which already costs the descriptor's conditional create and the hint swap. No LIST, no PUT, nothing per index or over time. Compat versus scale: a create is once per index, so one GET in tens of requests over its life is negligible at 10M tenants.

## Switch

The existing variable, now default on. Measured downside: the one GET on a create, and two on a request that names a pipeline.

## Risks

- A deployment that creates indices at a very high rate pays one GET each; `OSS_INDEX_TEMPLATES=false` removes it.
- Template sets are deployment-wide and the routes are admin-only under security (`security_authz_all_access.rs`); a set over 8 MiB (`DEFAULT_DOC_CACHE_BYTES`) is read through every time, which the set's own document limits bound.
