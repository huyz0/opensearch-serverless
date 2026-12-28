# Index mapping limits

## Serves

Stock-compat report I-2: indices that map more than 1,000 fields (logs with wide dynamic fields, Dashboards saved-object indices) set `index.mapping.total_fields.limit`, `index.mapping.depth.limit` or `index.mapping.nested_fields.limit` at create; this node refused all three as unknown settings.

## Change

- `PUT /{index}` accepts the three settings and stores them in the descriptor, with stock's defaults (1,000, 20, 100) when unset. The create's mapping is checked against them, so a create with 1,500 mapped fields and `total_fields.limit: 2000` is accepted.
- `PUT /{index}/_mapping` merges against the index's limits; dynamic mapping while writing (a document that adds fields, a document's depth, nested arrays) keeps them too. A shard reads them when it opens, and mapping growth reads them from the descriptor it swaps.
- The error texts are stock's, with the index's value in place of the default (`Limit of total fields [2000] has been exceeded`, `Limit of mapping depth [3] has been exceeded due to object field [a.b.c]`, `The depth of the field has exceeded the allowed limit of [3]. This limit can be set by changing the [index.mapping.depth.limit] index level setting.`).
- The reader replays documents the writer admitted, with no limit, and its own bound on the fields of one mapping is the ceiling below (it was 1,000).
- **Differs:** the settings are static (a create sets them; `PUT /{index}/_settings` refuses them with 501, as it refuses the other create-only settings), where stock lets them change on a live index. A value above `50,000` fields, `30` depth or `10,000` nested objects is refused at create (400) and a restored stock index with a larger value is held at the ceiling, where stock has no ceiling: each bounds one mapping's size (the reader holds a mapping of about 50,000 fields in its 8 MiB token budget) and one document's parse recursion. `index.mapping.nested_objects.limit`, `index.mapping.field_name_length.limit`, `index.mapping.total_fields.ignore_dynamic_beyond_limit` and `index.mapping.ignore_malformed` stay refused (unknown) as before.

No switch: an unset setting gives the old limits exactly.

## Acceptance criteria

- AC-1: a mapping parsed with limits honours them: total fields (parse, merge, dynamic growth while parsing a document), object depth (mapping, document, nested arrays) and nested fields; a mapping with default limits behaves as before.
- AC-1b: an index with a raised total-fields limit takes a document with more fields than the default, the reader finds it, and a document past the raised limit fails with the index's number; a depth limit fails a deeper document.
- AC-2: `Limits::of_settings` reads flat or nested settings JSON, and a missing or out-of-range value keeps the default.
- AC-3: a create accepts the three settings with values from the least (0 fields, 1 depth, 0 nested) to the ceiling, stores them, and refuses a non-number, a negative number and a value above the ceiling with 400.
- AC-4: a create's mapping with more fields than the default is accepted under a raised `total_fields.limit` and refused under the default; `PUT _mapping` adds fields up to the index's limit and refuses past it with the index's number in the message.
- AC-5: a settings update of any of the three is refused with 501 and changes nothing.

## Test plan

`crates/doc/tests/it/limits.rs`, `crates/doc/src/mapping/limits.rs` (unit), `crates/node/tests/server/index_route/create_settings.rs`, `mapping_put.rs` and `crates/node/tests/server/settings_route.rs`.

## S3 request budget

None: the limits are read from the descriptor record a shard open and a mapping update already read.

## CPU and memory

The reader's per-mapping field bound rises from 1,000 to 50,000, so a search over an index that raised its limit holds up to 50× the field table of a default index (only an index that asked for it). A mapping an index gives its own limits is copied once when its shard opens (the interner shares the default-limit mapping); `of_settings` parses the settings JSON once a shard open and once a mapping growth.
