# PPL, slice 9: describe

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md). The reference is the recorded `ppl-describe` (stock 3.10.0): `describe compat-sql`.

## Change

`describe <index>` answers from the index's mapping alone, in the JDBC column set the SQL `DESCRIBE TABLES` uses, with PPL type names (`bigint`, `int`, `string`, `timestamp`, `struct`) and a schema typed `string`, `int` and `smallint`. Ordinals start at 0. The top level is in the plugin's hash order and an object is followed by its fields in name order. The node reads the mapping once and checks permission on the one name, as it does for SQL `DESCRIBE`; no search runs. A pattern, a list of names, a trailing pipeline, or a field whose type has no recorded PPL name is a 400.

## Acceptance criteria

- AC-1: `ppl-describe` gives stock's schema and rows (`crates/query/tests/it/recorded_ppl.rs`, it leaves `LATER`).
- AC-2: ordinals, type names, the object-then-fields order and the row limit (`crates/query/tests/it/ppl_describe.rs`); a built index answers through the node (`crates/node/tests/it/sql_dedup.rs`).
- AC-3: only `describe <one plain name>` is taken, and an unrecorded type is a 400.

## S3 request budget

The mapping read the SQL `DESCRIBE` already makes; no new request.

## Switch

None. This statement was a 400.

## Risks

- The recorded index has one object of two fields, so name order inside an object is asserted, not recorded. The type names of types the corpus lacks are refused rather than guessed.
