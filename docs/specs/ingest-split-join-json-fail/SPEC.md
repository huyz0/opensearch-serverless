# Ingest `split`, `join`, `json` and `fail`

## Serves

Stock-compat report G-24: log pipelines (Filebeat modules, Logstash `pipeline =>`) lean on more processors than the nine this node ran. These four need no engine beyond the one the tree already has. Ported from `ingest-common`'s `SplitProcessor`, `JoinProcessor`, `JsonProcessor` and `FailProcessor` (3.x source in the fork's `modules/ingest-common`; no stock recording was made, so the expected bodies are read from that source, not recorded).

## Change

- `split` (`field`, `separator`, `target_field`, `ignore_missing`, `preserve_trailing`): cuts a string on the regular expression `separator`. Trailing empty strings are dropped unless `preserve_trailing`; a leading empty string stays; a string the separator does not match is the one-element list of itself.
- `join` (`field`, `separator`, `target_field`): joins a list's elements, each as Java's `toString` writes a string, number, boolean or null. 
- `json` (`field`, `target_field`, `add_to_root`): parses a string as JSON into `target_field` (default `field`), or with `add_to_root` copies the members of the parsed object into the document's root. `target_field` beside `add_to_root` is refused at store time.
- `fail` (`message`): fails the document with `message`; `ignore_failure` and `on_failure` handle it like any processor's failure. A message with a `{{` template is refused, as every processor's value is.
- **Differs:** a `split` separator runs on the `regex` crate, not `java.util.regex`. A pattern it cannot compile (look-around, back-references), one with an inline flag group other than `(?:`, `\v` or a word boundary, one that can match the empty string and one over 4 KiB are refused at store time. Patterns that compile but still differ: `\d`, `\s` and `\w` match Unicode characters (Java's match ASCII), `.` stops only at `\n` (Java's also at `\r` and the Unicode line separators), and `$` does not match before a final line terminator. `join` writes an element as Java's `toString` does (numbers as `Double` or `Integer` print, a map as `{a=1}`) but fails the document on a null element (Java throws). `json` reads a non-string value as its Java `toString`, so a map or list field fails to parse as in stock; a missing field fails (except with `add_to_root`, which reads the literal top-level key and fails as a non-map); an empty string parses as null; text with trailing content after the first value fails (stock reads the first value only). `fail` answers `illegal_argument_exception` where stock answers `fail_processor_exception`. Limits: a `join` separator and a `fail` message of at most 4 KiB, a `join` result of at most 8 MiB and a `split` of at most 65,536 pieces, each failing the document.
- The error texts are stock's where the source gives one: `field [f] not present as part of path [f]`, `field [f] of type [T] cannot be cast to [java.lang.String]` (`[java.util.List]` for `join`), `field [f] is null, cannot split.` and `... cannot join.`, `cannot add non-map fields to root of document`.

No switch: the old behaviour was a refusal at store time, and each new processor runs only over the document in hand.

## Acceptance criteria

- AC-1: `split` on `[,;]` turns `"a,b;c,,"` into `["a","b","c"]`; with `preserve_trailing`, `"a,b,,"` keeps both trailing empties; `",a"` keeps its leading one; an unmatched string and `""` are one-element lists.
- AC-2: `split` of a missing field, a number and a null fails with stock's texts, and `ignore_missing` skips a missing field.
- AC-3: a separator that is not a pattern, that can match nothing, that holds an inline flag, `\\v` or `\\b`, that is over 4 KiB or that is missing is refused when the pipeline is stored.
- AC-4: `join` writes a list as one string with Java's `toString` of each element (a map as `{a=1}`, `1e3` as `1000.0`), an empty separator and an empty list as `""`, and fails a non-list, a null, a null element and a result over 8 MiB.
- AC-5: `json` parses into the target (default the field) or the root, merges into the root over an existing key, treats an empty string as null, and fails a non-object at the root, bad JSON, a map-valued field, a missing field, and `add_to_root` with `target_field`.
- AC-6: `fail` fails with its message (an empty one included) unless `ignore_failure` or `on_failure` handles it; a missing message, a template and a message over 4 KiB are refused when stored.
- AC-1b: `split` of `","` is `[]`, or `["",""]` with `preserve_trailing`; `ignore_missing` skips a null; a field that splits into over 65,536 pieces fails.

## Test plan

`crates/coordinator/tests/it/ingest_strings.rs`.

## S3 request budget

None: processors run in memory over one document; the stored pipeline is read as before.

## CPU and memory

One document's working copy, as the other processors. The separator is compiled once a pipeline a bulk, at most 256 KiB of program.
