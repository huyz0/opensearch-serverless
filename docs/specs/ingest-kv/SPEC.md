# Ingest `kv`

## Serves

Stock-compat report G-24: the `kv` processor, which splits a log line such as `a=1&b=2` into fields, as `ingest-common`'s `KeyValueProcessor` runs it.

## Change

- `field`, `field_split` and `value_split` are required. `field_split` cuts the string at every match (trailing empty pieces dropped, as `Pattern.split(input, 0)`), `value_split` once at the first match (`split(input, 2)`); a piece with no `value_split` fails the document with `field [f] does not contain value_split [v]`.
- `target_field` (a non-empty one) and `prefix` build the path of each key (`<target>.<prefix><key>`). `include_keys` and `exclude_keys` filter by the trimmed key. `trim_key` and `trim_value` strip the leading and trailing run of the characters named; `strip_brackets` removes one leading `( [ < " '` and one trailing `] ) > " '` from the value before it is trimmed. Java's `$` stops before a final line terminator, and so does the trimming here.
- A key already in the document becomes a list with the new value after it (a null counts as a value); a missing one is set to the string. A missing field is `field [f] doesn't exist` and a null one `field [f] is null, cannot extract key-value pairs. ` unless `ignore_missing`; a non-string field fails as the other string processors.
- Refused at store time: a split pattern the `regex` crate reads differently from Java (inline flags, named groups, `\v`, word boundaries), an invalid pattern, one that can match the empty string, a trim set with character-class syntax or a control character, an empty trim set, a template (`{{`), text over 4 KiB, and lists over 4,096 keys.

## Acceptance criteria

- AC-1: pairs become string fields, the first `value_split` cuts, a repeated or existing key becomes a list, a dotted key makes an object, and a pattern splits.
- AC-2: `target_field`, `prefix`, `include_keys` and `exclude_keys` shape the keys.
- AC-3: `trim_key`, `trim_value` and `strip_brackets` read as Java's regex replacement does, including before a final line terminator.
- AC-4: a missing, null, non-string or malformed field fails with Java's message, and `ignore_missing` skips the first two.
- AC-5: a definition this node would run differently, and one over a bound, is refused at store time; each bound is exact.
- AC-6: `kv` is in the list of supported processors.

## Not covered

Java's zero-width split rules (such patterns are refused), character-class syntax in `trim_key` and `trim_value`, and non-ASCII regex classes. No stock node was run: the Java source is the reference.
