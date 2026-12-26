# `regexp` flags and `max_determinized_states`

## Serves

The `[regexp] [flags] other than ALL` and `[max_determinized_states] other than the default` refusals of [compatibility](../../compatibility.md), on every field type a `regexp` runs on: text and keyword fields (a term walk) and `wildcard` fields ([wildcard-field](../wildcard-field/SPEC.md)).

## Change

Ported from `RegexpFlag.resolveValue` and `RegexpQueryBuilder` (server/src/main/java/org/opensearch/index/query/), which pass the flags to Lucene's `RegExp` as its syntax flags.

- `flags` is a `|`-separated list of `INTERSECTION`, `EMPTY`, `ANYSTRING`, `INTERVAL`, `NONE` and `ALL`, in either case; `ALL` wins wherever it stands, `NONE` and empty names add nothing, an unknown name answers 400 `illegal_argument_exception` `Unknown regexp flag [name]`. `flags_value` is a number of those bits (`65535` and Lucene's `255` are `ALL`); the last of `flags` and `flags_value` wins.
- An operator whose flag is off is an ordinary character: `&` without `INTERSECTION`, `#` without `EMPTY`, `@` without `ANYSTRING`, and `<` without `INTERVAL` (a `<` that meets only one of `AUTOMATON` and `INTERVAL` fails as Lucene fails). The required trigrams of a `wildcard` field are taken from the pattern so read.
- `COMPLEMENT` (and a `flags_value` with its bit or any unknown bit) stays refused with the usual "not supported" 400, and so do `flags` other than `ALL` beside `case_insensitive`.
- `max_determinized_states` is read (a negative value is still a 400) and not enforced: the matcher bounds its own work (`index.max_regex_length`, a step budget, 20,000 automaton states), so a pattern stock refuses as too complex is served; one past those states fails the search, as it does in stock.

## Acceptance criteria

- AC-1: `flags` and `flags_value` parse to the Lucene syntax flags, and the refused forms answer 400.
- AC-2: through HTTP on a keyword field, an operator whose flag is off is a literal and the same pattern under `ALL` matches.
- AC-3: the same on a `wildcard` field, and stock's recorded `flags: NONE` and `max_determinized_states` answers are matched.

## S3 request budget

None added: the query runs over the segments the search already reads.

## Switch

None: a refusal becomes an answer.

## Tests

`regexp_reads_its_flags_and_its_determinization_limit` (reader), `search_regexp_flags` (node), `boot_wildcard`, and the stock replay in crates/compat/tests/node_cluster/wildcard.rs.
