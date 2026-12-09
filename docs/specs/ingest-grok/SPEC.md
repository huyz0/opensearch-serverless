# Ingest `grok`

## Serves

Stock-compat report G-24: Logstash and Filebeat pipelines parse log lines with the `grok` processor. Ported from `ingest-common`'s `GrokProcessor` and the `libs/grok` library (3.x source in the fork; no stock recording was made, so the expected bodies are read from that source).

## Change

- `grok` (`field`, `patterns`, `pattern_definitions`, `ignore_missing`): matches `field`'s text with the first pattern of `patterns` that matches anywhere in it and writes each named capture (`%{PATTERN:name[:type]}`) to the field `name` (a dotted name makes nested objects). `type` is `int`, `long`, `float`, `double` or `boolean`; any other word, and no type, is a string. `%{PATTERN}` without a name matches and captures nothing.
- The 313 patterns of the library (`grok-patterns`, `aws`, `bacula`, `bind`, `bro`, `exim`, `firewalls`, `haproxy`, `java`, `junos`, `linux-syslog`, `maven`, `mcollective-patterns`, `mongodb`, `nagios`, `postgresql`, `rails`, `redis`, `ruby`, `squid`) are built in; `pattern_definitions` adds to them or replaces one.
- Expansion follows `Grok.toRegex`: a reference becomes `(?<PAT:name>…)` when named, `(?:…)` when not; unknown patterns fail with `Unable to find pattern [X] in Grok's pattern dictionary`, circular ones with `circular reference in pattern …`, wrapped as `[patterns] Invalid regex pattern found in: [..]. <reason>`. Several patterns are tried as one alternation `(?:p1)|(?:p2)`.
- The pattern runs on Oniguruma with Ruby syntax, the engine Joni ports, so lookbehind, atomic groups and possessive quantifiers read as in stock.
- A missing field fails with `field [f] not present as part of path [f]`, a null one with `field [f] is null, cannot process it.`, a non-string with the cast message, no match with `Provided Grok expressions do not match field value: [text]`; `ignore_missing` skips a missing or null field. A failed conversion fails with `For input string: "x"`.
- **Differs:** `trace_match` and `capture_all_matches` set to true are refused at store time. Matching is bounded in place of the library's watchdog timer: the engine's step cap for each start offset is 50,000,000 over the text length (at least 200), so a match costs about that many steps in all, and its stack is capped at 8 MiB; a pattern over a cap fails the document with `grok pattern matching failed: …`. A field over 256 KiB fails the document. A very backtracking pattern on a long line may fail here where stock would finish. A pattern is at most 8 KiB, a processor takes at most 256 patterns and 256 definitions, an expansion is at most 10,000 references and 256 KiB. A definition `%{X=…}` inside an expression is read and ignored, as stock does. Only the patterns an expression reaches are checked for loops, not the whole bank. A float or double that is not finite, or written with `f`/`d`, hex or `NaN`, fails the document. The members a run adds are in capture order, not the library's hash order.

No switch: the old behaviour was a refusal at store time.

## Acceptance criteria

- AC-1: named captures are written as strings; unnamed ones write nothing.
- AC-2: `int`, `long`, `float`, `double`, `boolean`, `string` and an unknown type convert; a number that does not fit fails the document.
- AC-3: several patterns run as one alternation, so the leftmost match wins and, at one offset, the earlier pattern; none matching fails with stock's text.
- AC-4: `pattern_definitions` adds a pattern and replaces a built-in one.
- AC-5: a nested built-in pattern keeps its inner captures; a dotted name nests.
- AC-6: a group that did not take part writes nothing; one reference text used twice takes the first group that matched.
- AC-7: missing, null and non-string fields fail with stock's text; `ignore_missing` skips.
- AC-8: unknown and circular patterns, an empty or absent `patterns`, and a bad regex are refused when stored.
- AC-9: `trace_match` or `capture_all_matches` true and an unknown option are refused.
- AC-10: a catastrophic pattern fails the document in bounded time.
- AC-11: lookbehind and atomic groups run.
- AC-12: an expansion over 256 KiB is refused.
- AC-13: a field named by captures of different reference texts holds a list, as the library's map extracter makes it.
- AC-14: an unanchored catastrophic pattern over a long text fails in bounded time; text over 256 KiB is refused.
- AC-15: multibyte text is captured whole; the leftmost alternative wins.

## Test plan

`crates/coordinator/tests/it/ingest_grok.rs`.

## S3 request budget

None: processors run in memory over one document.

## CPU and memory

The expression is expanded and compiled once a pipeline a bulk, bounded by the limits above; a match is bounded by the engine limits.
