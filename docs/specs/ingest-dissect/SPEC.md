# Ingest `dissect`

## Serves

Stock-compat report G-24: the `dissect` processor, which cuts a string by the delimiters of a pattern, as `libs/dissect`'s `DissectParser` runs it for `ingest-common`'s `DissectProcessor`.

## Change

- `field` and `pattern` are required; `append_separator` (default empty) joins appended values; `ignore_missing` skips a missing or null field.
- The pattern is Java's: an optional leading delimiter, then `%{key}delimiter` pairs. Key modifiers: `+name` appends in line order, `+name/N` appends at order N, `*name` with `&name` names a field by one value and sets it to the other, `?name` and an empty key read and drop a value, and a trailing `->` skips repeated delimiters to the right. A plain key whose name is also appended joins the append.
- The line is walked byte by byte against each key's delimiter as Java does; the last key takes the rest of the line when it has no delimiter, and a pair left unmatched fails the whole dissect with `Unable to find match for dissect pattern: P against source: S`.
- Pattern faults use Java's messages: `Unable to parse pattern: P Reason: Unable to find any keys or delimiters.`, `Unable to parse key: K Reason: multiple modifiers are not allowed.` / `The key name could be determined`, and the reference association error.
- Results are set as paths, in the order simple keys, references, appends.

## Differs

- A key that ends in a line terminator, an append order over 32,767 (Java throws a `NumberFormatException`), and a reference name used by two `*` or two `&` keys (Java would set a null name) are refused at store time with a named message.
- The reference association error names the first failing name in pattern order (Java's is `HashMap` order).
- Values with invalid UTF-8 (from a leading delimiter that is not ASCII, whose UTF-16 length Java uses as a byte offset) decode lossily.

## Acceptance criteria

- AC-1: keys and delimiters cut a line: leading and trailing delimiters, multi-byte text, nested names, a repeated name, the rest of the line for the last key.
- AC-2: consecutive delimiters give empty values unless `->` skips them.
- AC-3: append keys join in line or `/N` order with `append_separator`.
- AC-4: `*` and `&` keys set a field named by a value.
- AC-5: `?` and empty keys are dropped.
- AC-6: a pattern Java refuses, or this node refuses as above, is refused at store time with the message.
- AC-7: a line that does not match fails naming the pattern and the line.
- AC-8: a missing, null or non-string field fails as Java does, and `ignore_missing` skips the first two.
- AC-9: a definition missing `field` or `pattern`, or with a wrong-typed option, is refused.
- AC-10: `dissect` is in the list of supported processors.

## Not covered

No stock node was run: the Java source and its tests are the reference.
