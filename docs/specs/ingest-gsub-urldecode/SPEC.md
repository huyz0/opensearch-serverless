# Ingest `gsub` and `urldecode`

## Serves

Stock-compat report G-24: two more of the string processors log pipelines lean on, as `ingest-common`'s `GsubProcessor` and `URLDecodeProcessor` run them. Both read a string field and write a string, as `lowercase` and `trim` do (`field`, `target_field`, `ignore_missing`).

## Change

- `gsub` (`pattern`, `replacement`): every match of the regular expression `pattern` is replaced by `replacement` with `Matcher.appendReplacement`'s reading: `\x` is the character `x`, `$n` is group `n` (more digits join it while the number is still a group), an unmatched group is empty. Errors Java raises only when a match is replaced (`Illegal group reference`, `No group n`, `character to be escaped is missing`, `${name}` since no group here is named) are raised then, as the document's failure.
- `urldecode`: `+` is a space and `%XX` a byte; bytes that are not UTF-8 become U+FFFD. A bad escape fails the document with Java's message.
- Refused at store time: a `gsub` `pattern` the `regex` crate would run differently from `java.util.regex` without failing (inline flags and named groups, `\v`, word boundaries) or that can match the empty string (Java also replaces an empty match beside a non-empty one), a pattern or replacement over 4 KiB, and an invalid pattern.

## Acceptance criteria

- AC-1: `gsub` replaces every match, takes `target_field` and `ignore_missing`, and reads `$n` and `\` as Java does, including `$12` with fewer than 12 groups.
- AC-2: a `gsub` replacement fault is the document's failure when a match is replaced, not before.
- AC-3: `gsub` refuses at store time an empty-matching, flagged or invalid pattern.
- AC-4: `urldecode` decodes `+`, `%XX` and UTF-8, replaces bad UTF-8, and fails a bad escape.
- AC-5: both fail a missing or non-string field as `lowercase` does, and both are in the list of supported processors.

## Not covered

`${name}` references (no named group is accepted), the exact text of Java's `URLDecoder` error beyond its first words (it comes from the source, no stock node was run).
