# Index templates and ingest pipelines at boot

## Serves

The snapshots, templates, ingest and auth milestone: a booted node can serve the template routes, apply a template at create, serve the pipeline routes and run a pipeline a write names. [create-templates](../create-templates/SPEC.md), [template-routes](../template-routes/SPEC.md), [pipeline-routes](../pipeline-routes/SPEC.md) and [bulk-ingest](../bulk-ingest/SPEC.md) built these behind `Config::index_templates` and `Config::ingest_pipelines`, which only an assembled node's tests could set.

## Change

Two variables read at boot, each a boolean, `OSS_INDEX_TEMPLATES` on by default since [templates-default-on](../templates-default-on/SPEC.md), `OSS_INGEST_PIPELINES` on since [templates-default-on](../templates-default-on/SPEC.md):

- `OSS_INDEX_TEMPLATES` (`serverless.index_templates.enabled`): serve `/_index_template` and `/_component_template`, and make a create inherit from the winning template.
- `OSS_INGEST_PIPELINES` (`serverless.ingest.pipelines.enabled`): serve `/_ingest/pipeline`, and run the pipeline a bulk item or a `_doc` write names.

A value other than `true` or `false` refuses to start, as every other switch does. The two stand alone.

## Acceptance criteria

- AC-1: a node started with no variable serves both route sets (since templates-default-on); `OSS_INDEX_TEMPLATES=false` removes only the template routes and `OSS_INGEST_PIPELINES=false` only the pipeline routes. Test: `a_booted_node_serves_the_template_and_pipeline_routes_only_when_each_is_set`.
- AC-2: the two read as set, templates on and pipelines off by default, each settable alone, and a value that is no boolean is refused. Test: `templates_are_on_and_pipelines_off_until_set_and_each_stands_alone`.

## S3 request budget

Off: no request, as before. On: the budgets of the four specs above (a marker GET on a create with no template stored; a marker GET on a bulk that names a pipeline). No LIST.

## Switch

Templates are on by default since [templates-default-on](../templates-default-on/SPEC.md) (a create costs one marker GET more). Pipelines stay off: with them on every write holds the run's buffers of the request pool, measured there.
