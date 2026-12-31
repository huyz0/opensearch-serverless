# Stock mapping merge

Stock OpenSearch 3.10.0's put mapping merge in `oss-stock-mapping` ([ADR 0228](../../adr/0228-the-rust-leader-merges-mappings-with-a-port-of-java-s-mapper.md)): given the indices a put mapping names and the request's source, the index metadata a Java cluster manager would publish, or the exception it would answer. The leader's handlers for `indices:admin/mapping/auto_put` and `put` are a later change.

## Scope

- **The task** (`MetadataMappingService.PutMappingExecutor.applyRequest`): each index's mapping recovered (`MAPPING_RECOVERY`, parse errors wrapped as `Failed to parse mapping [_doc]: ...`), the update parsed and merged with each first, then each merged and validated with limits; any failure fails the request; nothing published when no mapping changed; a changed index gets mapping version + 1, every named index version + 1; the new `MappingMetadata` is the merged source deflated, with its CRC32 and `_routing.required`.
- **Parsing** (`DocumentMapperParser`): the type unwrapped (by name or the existing type), root options, metadata fields (`_source`, `_routing`, `_data_stream_timestamp`, `_field_names` configurable; the rest "is not configurable"), `_meta` in Java `HashMap` order, leftovers named; root children named as metadata fields refused as `MappingLookup` refuses them.
- **Merging** (`MAPPING_UPDATE`): objects and nested objects (dynamic, enabled, includes), fields (parameter conflicts listed as Java lists them, type changes, multi-fields merged by name, `copy_to` replaced), root options replaced when given, `_meta` replaced when given, metadata fields merged.
- **Writing** (`toXContent`): each mapper's own parameter order and serializer checks, children and multi-fields sorted by full name, the source written before `fixRedundantIncludes`.
- **Validation**: `copy_to` rules, partitioned routing, index sort on nested fields, total fields, depth, field name length and nested limits, with the first failure in Java's `HashMap` order.
- **Refused by name** (`Kind::Unsupported`): see the crate README's limits.

## Acceptance criteria

- AC-1: every case Java recorded in `crates/stock-mapping/tests/fixtures/recorded.txt` replays: the recovered existing mapping's bytes, each update's merged bytes and changed flag, or its exception class and message; every `update!` is refused as unsupported.
- AC-2: the recordings cover each supported type with its parameters, conflicts, bad values and null values; objects, nested objects, dotted names, multi-fields and `copy_to`; root options and dynamic templates; `_meta` order with colliding hashes; metadata fields; every limit; partitioned and custom-analysis indices; the source written before redundant includes are fixed; and a dynamic update shaped as a data node sends it.
- AC-3: `put_mapping` raises versions only as Java does, keeps an unchanged index's mapping as it was, publishes nothing when nothing changed, fails the whole request when one index fails, and names a broken existing mapping, unreadable JSON, an oversized source and refused settings.
- AC-4: crate coverage at or above 95% of lines; module size, layering, port-map and crate-layout checks pass.
