# `relation` on a `range` query

## Serves

`range` with `relation` was refused ("[range] [relation] is not supported by this node yet"). Invariant: I-13 (REST matches OpenSearch 3.10.0).

## Change

- **`relation`** is read as `RangeQueryBuilder.relation` reads it, by `ShapeRelation.getRelationByName`, case aside: `intersects`, `contains` and `within` are allowed; `disjoint` is refused with `illegal_argument_exception` "[range] query does not support relation [disjoint]", and any other value with "<value> is not a valid relation". A `null`, an object or an array is refused with `illegal_state_exception` "Can't get text on a VALUE_NULL at <line>:<column>" (and so on), as `parser.text()` refuses it.
- Only a range field (`integer_range` and the rest) reads the relation. On every other field `SimpleMappedFieldType.rangeQuery` and `DateFieldType.rangeQuery` ignore an allowed one, so the query is the one built without it.
- **Still differs:** a range field is not searched by this node, with or without `relation`.

No blob request, round trip or allocation is added outside the error path.

## Acceptance criteria

- AC-1: a `range` with `relation` `within`, `CONTAINS` or `Intersects` parses to the query it parses to without it; `disjoint`, an unknown name, a number, `null`, an object and an array are refused with OpenSearch's messages.
- AC-2: over HTTP, a `range` with `relation: within` on a keyword field answers the hits it answers without it, and `relation: disjoint` answers 400 with OpenSearch's message.
