# oss-stock-mapping

Stock OpenSearch's mapping merge, so a Rust cluster manager in a stock cluster answers a put mapping (a data node's dynamic `indices:admin/mapping/auto_put`, or an explicit put) with the mapping bytes Java's would publish ([ADR 0228](../../docs/adr/0228-the-rust-leader-merges-mappings-with-a-port-of-java-s-mapper.md), [spec](../../docs/specs/stock-mapping/SPEC.md)). Sans-IO, ported from 3.10.0's `MetadataMappingService.PutMappingExecutor` and `MapperService.merge` with `MAPPING_UPDATE`. Identical bytes matter: a data node whose own merge disagrees with the published mapping asks the leader for `internal:cluster/node/mapping/refresh`.

## Owns
The put mapping task over the indices a request names (`service`): every index checked before any is merged, the merged `MappingMetadata` (deflated as `CompressedXContent`), mapping and index versions raised as Java raises them, nothing published when no mapping changed. `DocumentMapperParser.parse` and `Mapping` (`mapping`): the type unwrapped, the root object, the metadata fields and `_meta`, the source written before `fixRedundantIncludes`. The root's options and dynamic templates, carried and never evaluated (`root`); `ObjectMapper` and nested objects with dotted names (`object`); `ParametrizedFieldMapper`'s parameters, conflicts and multi-fields (`param`, `field`); the leaf types `text`, `keyword`, the numbers, `date`, `date_nanos`, `boolean`, `binary` and `ip` (`types`); the metadata fields `_source`, `_routing`, `_data_stream_timestamp` and `_field_names` (`metadata`); `MappingLookup`'s checks and limits and `DocumentMapper.validate` (`validate`); what an index's settings change (`ctx`); Java's `String.hashCode` and `HashMap` orders (`java_hash`).

## Depends on
`oss-doc` for its JSON tree, Java number text and date patterns; `oss-stock-cluster-state` for `IndexMetadata` and `MappingMetadata`; `oss-transport` for the deflate `CompressedXContent` uses. Nothing depends on it yet; the stock leader's host will.

## Entry points
`put_mapping(indices, source, max_source_bytes)` answers `None` when no mapping changed, or each index's `Applied` (new `IndexMetadata`, whether its mapping changed), or a `Failure` carrying Java's exception class and message; a `Kind::Unsupported` failure names what the port does not merge. Tests: `recorded_tests.rs` (every case Java recorded, `tests/fixtures/README.md`), and unit tests beside each module.

## Limits
- Refused by name: field types other than those above (an alias, `geo_point`, `object` types from plugins, ...), analyzers not built in or defined by the index (plugins add some), date formats `oss-doc` cannot read and locales other than root, `index_prefixes`, `fielddata_frequency_filter`, `dynamic_properties`, `disable_objects`, `derived` and `composite` fields, `context_aware_grouping`, an unknown `match_mapping_type`, a regex dynamic template in an update, derived-source and pluggable-format indices.
- An object's children are visited sorted where Java walks its hash trie; that only decides which of two failures is reported. A `HashMap` bucket Java turns into a tree is kept in insertion order.
