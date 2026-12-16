# Ingest `csv`

## Serves

Stock-compat report G-24: the `csv` processor, which breaks one CSV line into fields, as `ingest-common`'s `CsvProcessor` and `CsvParser` run it.

## Change

- `field` and `target_fields` (a non-empty list of non-empty names, at most 4,096) are required. `quote` (default `"`) and `separator` (default `,`) are one UTF-16 unit each; `trim` (default false) strips spaces and tabs around bare fields; `empty_value` (any JSON, not null) is set for an empty field, which is skipped without it; `ignore_missing` skips a missing or null field.
- The parser is Java's state machine over UTF-16 units: RFC 4180 quoting with `""` as an escaped quote, whitespace allowed before and after a quoted field, no quote, CR or LF inside a bare field. Fields beyond the last header are ignored; headers beyond the last field are not set (a trailing separator adds no empty field). A bare field's trailing spaces are kept at the end of the line when `trim` is on, as Java does.
- Failures use Java's messages and its UTF-16 indexes: `Illegal character inside unquoted field at N`, `character 'c' after quoted field at N`, `Unmatched quote`, `field [f] not present as part of path [f]`, `field [f] is null, cannot process it.`, and the cast error for a field that is not a string.
- Templates are not read: `csv` takes its names literally, as stock does.

## Acceptance criteria

- AC-1: fields are cut, quoted, unescaped and written under the headers, with fewer or more fields than headers handled as above.
- AC-2: an empty field is skipped, or set to `empty_value` of any JSON type.
- AC-3: `trim` and a custom `quote` and `separator` read as Java's parser does.
- AC-4: a malformed line fails with Java's message and index.
- AC-5: a missing, null or non-string field fails as Java does, and `ignore_missing` skips the first two.
- AC-6: a definition Java refuses (bad `quote` or `separator`, no or empty `target_fields`) or this node cannot run (over 4,096 headers, an empty header name, a null `empty_value`) is refused at store time.
- AC-7: `csv` is in the list of supported processors.

## Not covered

A substring range Java would refuse with `StringIndexOutOfBoundsException` (the parser cannot reach one). No stock node was run: the Java source and its tests are the reference.
