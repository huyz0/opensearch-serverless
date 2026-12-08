# Ingest `date`

## Serves

Stock-compat report G-24: Filebeat and Logstash pipelines set `@timestamp` with the `date` processor. Ported from `ingest-common`'s `DateProcessor` (3.x source in the fork; no stock recording was made, so the expected bodies are read from that source).

## Change

- `date` (`field`, `formats`, `target_field`, `timezone`, `locale`, `output_format`): reads `field`'s text (a number as Java's `toString`), tries each of `formats` in order and writes the first match to `target_field` (default `@timestamp`) as `yyyy-MM-dd'T'HH:mm:ss.SSSXXX` in UTC, e.g. `2024-01-02T03:04:05.006Z`.
- `formats` entries: `ISO8601` (read as `date_optional_time`), `UNIX` (seconds, with an optional fraction), `UNIX_MS` (milliseconds), or a `java.time` pattern from the set the `date` field mapping reads (`yyyy`, `MM`, `dd`, `HH`, `mm`, `ss`, `SSS`; an offset is read in `ISO8601` only).
- No match fails the document with `unable to parse date [<text>]`; a missing field with `field [f] not present as part of path [f]`.
- **Differs:** only `timezone` UTC (`UTC`, `Z`, `GMT`, `+00:00`, `+0000`, `+00`, absent) and `locale` English (absent, `en`, `ENGLISH`, `en-US`, `en_US`) run; any other is refused at store time. `output_format` other than the default is refused. `TAI64N`, a pattern with letters the mapping does not read (month names, zone names, am/pm) and a pattern with no year are refused at store time. `ISO8601` is the lenient `date_optional_time` of the date mapping, so it also reads unpadded fields (`2024-1-2`) where Java's may not. `UNIX` reads decimal text only: an exponent (`1.7E9`, as a JSON float prints) and a value that overflows are refused, where Java's `Double.parseDouble` takes them. `UNIX_MS` reads whole milliseconds only, as `Long.parseLong`. A result with a year outside 0 to 9999 fails the document. A non-string `timezone`, `locale` or `output_format` is refused. Sub-millisecond digits are dropped.

No switch: the old behaviour was a refusal at store time.

## Acceptance criteria

- AC-1: `ISO8601`, `UNIX`, `UNIX_MS` and a `yyyy/MM/dd HH:mm:ss` pattern each write the default output into `@timestamp`, or into `target_field`.
- AC-2: formats are tried in order; no match fails with `unable to parse date [x]`; a missing field fails with stock's text.
- AC-3: a `timezone` other than UTC, a non-English `locale`, another `output_format`, `TAI64N`, an unserved pattern, no `formats` and an empty `formats` are refused when stored.

## Test plan

`crates/coordinator/tests/it/ingest_date.rs`.

## S3 request budget

None: processors run in memory over one document.

## CPU and memory

One document's work; patterns are parsed once a pipeline a bulk.
