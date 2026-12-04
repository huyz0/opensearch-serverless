# Spec: field aliases

Filebeat, Winlogbeat and ECS templates map `{"type":"alias","path":"..."}` fields, and Dashboards queries and sorts through them (compat report M-1). The type was refused as unsupported.

## Acceptance criteria

- AC-1: an `alias` field is accepted at create and on `PUT /{index}/_mapping`, echoed by `GET /{index}/_mapping`, and read back from a stored descriptor.
- AC-2: its `path` is required and must name an existing field that is not an alias and lies in the alias's `nested` scope; an alias is not allowed as a multi-field; each refusal has the plugin's wording. A merge is checked against the merged mapping.
- AC-3: a document that writes to an alias is 400 `Cannot write to a field alias [name].`
- AC-4: in a search, an alias in a query (`term`, `terms`, `match`, `match_phrase`, `range`, `exists`, `prefix`, `wildcard`, `regexp`, `fuzzy`, `multi_match` fields, `bool`, `nested`, `constant_score`, `dis_max`, `boosting`, a named query, and the other match types) and in a sort is replaced by its target before the query is built, for every caller of the query builder (search, count, explain, filters, rescore, collapse, post filter).
- AC-5: a part that reads a field and is not resolved (`aggs`, `docvalue_fields`, `fields`, `stored_fields`, `_source` filters, `script_fields`, `highlight`, `collapse`, `suggest`, `ext`, a geo sort, and a query kind that is not listed in AC-4, such as `query_string` or `function_score`) that names an alias is 400 `illegal_argument_exception` naming the part and the alias, never an empty answer.
- AC-6: `_field_caps` reports an alias with its target's type and capabilities.

## Cost

No request of its own. An index without an alias pays nothing: the rewrite runs only when the mapping has an alias, and clones the parsed query once.

## Not covered

An alias is refused, not resolved, in the parts of AC-5; they are the next slices. The check for AC-5 looks for an alias name among the part's parsed values, so a value equal to an alias name is refused too; naming the target avoids it. A `query_string` text such as `alias:value` is not read. Wildcard field patterns (`host.*`) do not expand to aliases.
