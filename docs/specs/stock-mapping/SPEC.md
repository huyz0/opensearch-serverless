# Stock mapping merge

Stock OpenSearch 3.10.0's put mapping merge in `oss-stock-mapping` ([ADR 0228](../../adr/0228-the-rust-leader-merges-mappings-with-a-port-of-java-s-mapper.md)): given the indices a put mapping names and the request's source, the index metadata a Java cluster manager would publish, or the exception it would answer. The leader's handlers for `indices:admin/mapping/auto_put` and `put` are a later change.

## Scope

- **The task** (`MetadataMappingService.PutMappingExecutor.applyRequest`): every index's mapping recovered (`MAPPING_RECOVERY`; a stored mapping the port cannot read is refused, since Java holds it), then the update parsed and merged with each, then each merged and validated with limits; any failure fails the request; nothing published when no mapping changed; a changed index gets mapping version + 1, every named index version + 1; the new `MappingMetadata` is the merged source deflated, with its CRC32 and `_routing.required`; the update, every stored mapping and every merged one are bounded by `max_source_bytes`; time is linear in the mapping's size.
- **Parsing** (`DocumentMapperParser`): the type unwrapped (by name or the existing type), root options, the whole root parsed before any mapper is built (so a parse error wins over a build error, as in Java), metadata fields (`_source`, `_routing`, `_data_stream_timestamp`, `_field_names` configurable; the rest, `_feature` among them, "is not configurable"), `_meta` in Java `HashMap` order, leftovers named; any field named twice (a metadata field, a multi-field, a text field's `._index_phrase`) or as an object refused as `MappingLookup` refuses it.
- **Merging** (`MAPPING_UPDATE`): objects and nested objects (dynamic, enabled, includes), fields (parameter conflicts listed as Java lists them, type changes, multi-fields merged by name, `copy_to` replaced), root options replaced when given, `_meta` replaced when given, metadata fields merged.
- **Writing** (`toXContent`): each mapper's own parameter order and serializer checks, children and multi-fields sorted by full name, the source written before `fixRedundantIncludes`.
- **Validation**: `copy_to` rules, partitioned routing, index sort on nested fields, total fields, depth, field name length and nested limits, with the first failure in Java's `HashMap` order.
- **Refused by name** (`Kind::Unsupported`): see the crate README's limits.

## Acceptance criteria

- AC-1: every case Java recorded in `crates/stock-mapping/tests/fixtures/recorded.txt` replays through `put_mapping`, each update over the index metadata the previous one published: the recovered existing mapping's bytes, each update's merged bytes and changed flag, or its exception class and message; every `update!` is refused as unsupported.
- AC-2: the recordings cover each supported type with its parameters, conflicts, bad values and null values; objects, nested objects, dotted names, multi-fields and `copy_to`; root options and dynamic templates; `_meta` order with colliding hashes; metadata fields; every limit; partitioned and custom-analysis indices; the source written before redundant includes are fixed; nulls, `-0` and non-finite numbers; parse-before-build error order; metadata and plugin names; custom date formats and locales the index already holds; and dynamic updates Java derived from real documents (`doc` cases), with and without dynamic templates.
- AC-3: `put_mapping` raises versions only as Java does, keeps an unchanged index's mapping as it was, publishes nothing when nothing changed, fails the whole request when one index fails, and names a broken existing mapping, unreadable JSON, an oversized source and refused settings.
- AC-4: crate coverage at or above 95% of lines; module size, layering, port-map, allocation and crate-layout checks pass.
- AC-5: a 60,000-field mapping merges in seconds in a debug build (the merge, the lookups and the JSON reader are linear).
