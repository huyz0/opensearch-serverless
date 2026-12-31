# 0228: The Rust leader merges mappings with a port of Java's mapper, in a stock crate of its own, refusing what it cannot match

**Status:** Proposed, 2026-12-31. The choice of crate and approach was decided by two independent reviews of the options brief (the project's `stock-mode/m5-manager-actions-options.md`, "Decision", Q2); this ADR records the design of that crate and goes to two reviews of its own with the code.

## Context

A Rust node leading a stock cluster ([ADR 0227](0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md)) receives `indices:admin/mapping/auto_put` whenever a Java data node indexes a document with a new field, and `indices:admin/mapping/put` from clients. Today it has no handler, so such writes fail. Java data nodes parse the mapping the leader publishes, merge it with their own, and when the bytes differ from what they would have written they send `internal:cluster/node/mapping/refresh` back. So a merge that is only semantically equal is not enough: the published `mappingSource()` must be Java's, byte for byte, including the order of `_meta` keys (a `HashMap`), of parameters (each mapper's own order), and the moment the source is written (before `fixRedundantIncludes`).

`oss-doc` has a mapping model, but it serves the serverless writer and deliberately differs from Java (dynamic templates evaluated, other limits, other messages). The options brief rejected adapting it (a stock crate may not depend on the serverless family) and rejected refusing every mapping update (writes adding fields would need a Java manager).

## Decision

1. **A new crate `oss-stock-mapping`, layer 3, stock family**, sans-IO, depending on `oss-doc` (JSON tree, Java number text, date patterns only), `oss-stock-cluster-state` (`IndexMetadata`, `MappingMetadata`) and `oss-transport` (deflate). Its entry point is `put_mapping(indices, source, max_source_bytes)`, a port of `PutMappingExecutor.applyRequest`: every index's mapping recovered and the update parsed and merged without validation first, then each merged with validation and limits; any failure fails the request; `None` when nothing changed, else each index with mapping version and index version raised as Java raises them, an unchanged index keeping its `MappingMetadata` as it was.
2. **Closest-to-Java port.** Type parsers, `ParametrizedFieldMapper.Parameter` (defaults, merge validators, serializer checks, conflict text), `ObjectMapper` and `RootObjectMapper` merges, `Mapping.merge` with `MAPPING_UPDATE`, `MappingLookup`'s checks and limits and `DocumentMapper.validate`, each in a module named for its Java class and listed in `port-map.tsv`. Exceptions carry Java's class name and message, so the leader can answer with the exception Java would throw.
3. **Refuse rather than guess.** Anything the port cannot reproduce exactly is a `Kind::Unsupported` failure naming it: field types other than text, keyword, the numbers, date, date_nanos, boolean, binary and ip; analyzers not built in or defined by the index (plugins add analyzers the leader cannot see); date formats `oss-doc` cannot read and non-root locales; dynamic properties, derived and composite fields, disable_objects, context-aware grouping; derived-source and pluggable-format indices. The leader turns that into the named refusal of the brief's Q4, so a client sees which mapping feature needs a Java manager.
4. **Dynamic templates are carried, never evaluated.** A dynamic update never holds templates (`mappingUpdate` clears them); an existing mapping's templates are parsed and written back as `DynamicTemplate.toXContent` writes them.
5. **Tested against Java.** `MappingRecordings.java` runs 3.10.0's own `MapperService` (with the minimal distribution's analysis-common and mapper-extras modules) over `cases.txt`; the crate replays every case and must produce the same bytes, the same changed flag, or the same exception class and message. A new behaviour is a new recording.

## Consequences

- Writes adding fields of the supported types succeed while a Rust node leads, without a mapping refresh round trip; others fail with a message naming what is missing.
- The supported set grows one type at a time, each with recordings. Plugin field types (k-NN and others) stay refused until ported.
- Wiring (`auto_put` and `put` handlers on the leader, batched at `HIGH` priority) is a separate change in `oss-node`.

## Rejected

- Reusing `oss-doc`'s or `oss-writer`'s merge: serverless semantics, other bytes, and a family boundary.
- Re-serializing through a generic JSON model and hoping orders match: parameter order and serializer checks are per mapper, and a single wrong byte costs a refresh per data node.
- Answering unknown types with Java's own "No handler for type" error: in a cluster with plugins the type may exist, so that message would be false.
