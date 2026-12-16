# Ingest `foreach`

## Serves

Stock-compat report G-24: the `foreach` processor, which runs one processor over every element of a list, as `ingest-common`'s `ForEachProcessor` does.

## Change

- `field` (a list) and `processor` (exactly one processor with its own options, including `ignore_failure` and `on_failure`) are required; `ignore_missing` skips a missing or null field.
- Each element is put at `_ingest._value` while the inner processor runs; whatever is there afterwards is the element of the rewritten list, which is written back once every element is done. A failure of the inner processor fails the foreach (its own `on_failure` or `ignore_failure` then apply) and leaves the list as it was.
- `_ingest` is a working member of the document here (stock keeps it as metadata): it is removed after each element, and a field of that name the document already had is put back. Nested foreach levels each see their own value.
- Nesting is bounded by the same depth as `on_failure`.

## Acceptance criteria

- AC-1: elements are rewritten through `_ingest._value`, including object elements, empty lists and an ignored inner failure.
- AC-2: the working `_ingest` member never stays in the document, and an existing one is restored.
- AC-3: an inner failure fails the processor with its message and runs the foreach's `on_failure`.
- AC-4: foreach nests and each level sees its own value.
- AC-5: a missing, null or non-list field fails as Java does, and `ignore_missing` skips the first two.
- AC-6: a definition Java refuses, or nested too deeply, is refused at store time.
- AC-7: `foreach` is in the list of supported processors.

## Not covered

Templates (`{{_ingest._value}}`) are not read by any processor here, so the value is reached by path only. No stock node was run: the Java source is the reference.
