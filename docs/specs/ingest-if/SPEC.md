# Ingest `if`

## Serves

Stock-compat report: the `if` option every ingest processor takes, a Painless condition that decides whether the processor runs on a document (the server's `ConditionalProcessor`). It is also what the `drop` processor waits for.

## Change

- `if` is a script source string, or an object with `source`, optional `params` and `lang` (only `painless`). It is compiled and checked once when the pipeline is stored or run, through the engine's ingest condition (`lucene_painless::ingest::Condition`, context 16: `ctx` read-only, a `boolean` result); a source that does not compile, or a typed non-boolean, is refused with `[if] script_exception: ...`.
- Like `script`, `if` needs the Painless native-compile switch; with it off a processor naming `if` is refused at store time.
- Per document the condition runs over `ctx`, the document. True runs the processor. False skips it, and its `on_failure` does not run. A throw (a missing parent is a `NullPointerException`) or a `def` that is not a boolean is that processor's failure, so its `on_failure` or `ignore_failure` apply.
- Nested processors (`on_failure`, `foreach`) take `if` the same way.

## Cost

One compile per pipeline use (one program a thread, kept by id), then one interpreted run and one `ctx` conversion per document and conditional processor. No requests to storage.

## Acceptance criteria

- AC-1: with scripts off an `if` is refused; with them on, a true condition runs the processor and a false one skips it, for expressions, bodies with `return`, `params` and nested fields.
- AC-2: a false `if` skips the processor and its `on_failure`; a throw is the processor's failure, taken by `ignore_failure` or `on_failure`.
- AC-3: a source that does not compile, a non-boolean, a bad shape, `lang`, `params` or an unknown option is refused; a `def` non-boolean fails the document.
- AC-4: nested processors take `if`.

## Not covered

`ctx` carries the document only: the metadata keys (`_index`, `_id`, `_version`) and `_ingest` are not in it. Stored script `id` conditions.
