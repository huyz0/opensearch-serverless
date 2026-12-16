# Ingest `pipeline`

## Serves

Stock-compat report G-24: the `pipeline` processor, which runs another stored pipeline over the same document, as the server's `PipelineProcessor` does.

## Change

- `name` is required and literal (a `{{template}}` is refused at store time, as for every processor here). The named pipeline's processors run in place over the document, then its own `on_failure` if one failed; a failure it does not handle fails the calling processor, whose `on_failure` or `ignore_failure` then apply.
- A pipeline that is already running (the one stored under the request's id, or one above it) cannot be called again: `Cycle detected for pipeline: NAME`. Calling the same pipeline twice in a row is not a cycle. Running pipelines inside one another is bounded at 32 (`pipelines are nested more than 32 deep at [NAME]`).
- A name that is not stored fails with `Pipeline processor configured for non-existent pipeline [NAME]`; a stored pipeline that does not compile fails with its reason.
- The node resolves names from the same snapshot of the pipeline set the request already read (no extra read), compiling each named pipeline once a request. `_simulate` of a stored pipeline resolves the same way; `_simulate` of a pipeline given in the body cannot resolve names and so fails a `pipeline` processor as a missing pipeline.

## Acceptance criteria

- AC-1: the named pipeline runs in place over the same document, nested and repeated.
- AC-2: a missing or uncompilable stored pipeline fails as above.
- AC-3: a pipeline that calls itself, or a loop, is a cycle.
- AC-4: nesting is bounded at 32.
- AC-5: failures are handled by the called pipeline's `on_failure`, the processor's `on_failure` and `ignore_failure`.
- AC-6: a definition without a name, with an empty name, a template or an unknown option is refused.
- AC-7: `pipeline` is in the list of supported processors.

## Not covered

Names that are templates. No stock node was run: the Java source is the reference.
