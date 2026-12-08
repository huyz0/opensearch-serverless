# Ingest `split`, `join`, `json` and `fail`

## Serves

Stock-compat report G-24: log pipelines (Filebeat modules, Logstash `pipeline =>`) lean on more processors than the nine this node ran. These four need no engine beyond the one the tree already has. Ported from `ingest-common`'s `SplitProcessor`, `JoinProcessor`, `JsonProcessor` and `FailProcessor` (3.x source in the fork's `modules/ingest-common`; no stock recording was made, so the expected bodies are read from that source, not recorded).

## Change

- `split` (`field`, `separator`, `target_field`, `ignore_missing`, `preserve_trailing`): cuts a string on the regular expression `separator`. Trailing empty strings are dropped unless `preserve_trailing`; a leading empty string stays; a string the separator does not match is the one-element list of itself.
- `join` (`field`, `separator`, `target_field`): joins a list's elements, each as Java's `toString` writes a string, number, boolean or null. 
- `json` (`field`, `target_field`, `add_to_root`): parses a string as JSON into `target_field` (default `field`), or with `add_to_root` copies the members of the parsed object into the document's root. `target_field` beside `add_to_root` is refused at store time.
- `fail` (`message`): fails the document with `message`; `ignore_failure` and `on_failure` handle it like any processor's failure. A message with a `{{` template is refused, as every processor's value is.
- **Differs:** a `split` separator runs on the `regex` crate, not `java.util.regex`: a pattern it cannot compile (look-around, back-references) is refused at store time, as is one that can match the empty string (Java's zero-width rules differ); `join` of a list that holds an object or a list fails the document (stock writes Java's map text); `json` of text with trailing content after the first value fails (stock reads the first value only).
- The error texts are stock's where the source gives one: `field [f] not present as part of path [f]`, `field [f] of type [T] cannot be cast to [java.lang.String]` (`[java.util.List]` for `join`), `field [f] is null, cannot split.` and `... cannot join.`, `cannot add non-map fields to root of document`.

No switch: the old behaviour was a refusal at store time, and each new processor runs only over the document in hand.

## Acceptance criteria

- AC-1: `split` on `[,;]` turns `"a,b;c,,"` into `["a","b","c"]`; with `preserve_trailing`, `"a,b,,"` keeps both trailing empties; `",a"` keeps its leading one; an unmatched string and `""` are one-element lists.
- AC-2: `split` of a missing field, a number and a null fails with stock's texts, and `ignore_missing` skips a missing field.
- AC-3: a separator that is not a pattern, that can match nothing, or that is missing is refused when the pipeline is stored.
- AC-4: `join` writes a list as one string (strings, numbers, booleans), an empty list as `""`, and fails a non-list, a null and an element that is an object.
- AC-5: `json` parses into the target or the root, merges into the root over an existing key, and fails a non-object at the root, bad JSON, and `add_to_root` with `target_field`.
- AC-6: `fail` fails with its message unless `ignore_failure`; a missing message and a template are refused when stored.

## Test plan

`crates/coordinator/tests/it/ingest_strings.rs`.

## S3 request budget

None: processors run in memory over one document; the stored pipeline is read as before.

## CPU and memory

One document's working copy, as the other processors. The separator is compiled once a pipeline a bulk, at most 256 KiB of program.
