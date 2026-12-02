# Query: the term-expanding interval rules

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds the `prefix`, `wildcard`, `regexp` and `fuzzy` rules of the `intervals` query (`crates/reader/src/dsl/queries/intervals_terms.rs`), ported from the `Prefix`, `Wildcard`, `Regexp` and `Fuzzy` providers of `IntervalsSourceProvider` at OpenSearch 3.10.0 over the engine's multi-term interval sources. They were refused as not supported ([query-intervals](../query-intervals/SPEC.md)); they nest in `any_of`, `all_of` and filters like any rule.

## Acceptance criteria

- AC-1: each rule is read as its `PARSER` reads it, with OpenSearch's defaults (`fuzzy`: `prefix_length` 0, `transpositions` true, `fuzziness` AUTO; `regexp`: flags ALL, `case_insensitive` false; `max_expansions` absent) and messages: a missing required field ("Required [prefix]", "Required [pattern]", "Required [term]"), an unknown field ("[wildcard] unknown field [x]"), a value of the wrong kind ("[prefix] prefix doesn't support values of type: VALUE_NUMBER"), a failure inside a field's parser ("[fuzzy] failed to parse field [fuzziness]") and a rule that is not an object.
- AC-2: the built source is Lucene's multi-term interval source, printed as the engine prints it (`MultiTerm(ab*)`): `prefix` and `wildcard` normalized by the field's analyzer (`TextFieldType.intervals(text, 0, UNORDERED, analyzer, true)`, `Wildcard.getSource`), `regexp` as written or case-insensitive, `fuzzy` the normalized term within `fuzziness.asDistance(term)` edits; each expanding to at most 128 terms, or `max_expansions` (0 or less meaning the default, as the providers read it); under `use_field` as `FIELD(u, ...)`; inside `all_of` like any source. Refused with Java's messages: a `max_expansions` past 1,024, a field without positions (for `wildcard`, `regexp` and `fuzzy`, any field but an indexed text one, as `checkPositions` answers), a `prefix` on a field that is not text (`MappedFieldType.intervals`), each checked on the `use_field` when given; refused as not supported: an `analyzer` other than `standard`, a field that pins an analyzer, `regexp` syntax flags other than ALL (`flags_value` winning over `flags`, an empty `flags` being ALL).
- AC-3: on a shard of three segments, each rule finds exactly the documents holding a matching word, scored above zero (`fuzzy` with and without transpositions), and inside an ordered `all_of` exactly those holding the words in order.

## Test plan

AC-1, AC-2 and AC-3 by `crates/reader/src/dsl/queries/intervals_terms_tests.rs`, AC-3 on a three-segment shard on the emulator against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the rules were dispatched: all 5 tests failed.

## S3 request budget

None added: terms are expanded from the term dictionaries of the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: rules refused before are now answered as OpenSearch answers them.

## Risks

Memory: each rule holds one pattern from the body's recording; the engine expands at most one term past `max_expansions` (at most 1,024) per segment, then refuses (lucene-rust #684).

Differs from OpenSearch:
- `prefix` on a field with `index_prefixes`: not served (the mapping refuses `index_prefixes`), so a prefix is never a term of the prefix field.
- Printed forms: a `regexp` prints the pattern as written, where Lucene prints `RegExp.toString()`; a `fuzzy` prints the normalized term and its edits (`ab~1`), where Java names it by the raw term. The name also appears in the too-many-terms error. The terms matched are the same.
- Refused, though OpenSearch answers: a named analyzer other than `standard`, a field that pins an analyzer (normalizing through an extension is not wired), `regexp` syntax flags other than ALL, including combinations such as `ALL|INTERSECTION` that Java reads as ALL.
