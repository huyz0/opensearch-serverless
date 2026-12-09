# Stored composable template settings previews

Return the prospective index settings for a stored composable template. The preview reads the existing immutable template snapshots, layers component templates, and reports overlapping template names and patterns.

## Acceptance criteria

- AC-1: Bodyless `POST /_index_template/_simulate/{name}` previews the stored template. `POST /_index_template/_simulate_index/{name}` picks the highest-priority composable template. A missing name or an index with no match receives the stock 400 or empty 200 body, respectively.
- AC-2: Settings and overlap objects use the stock shape when mappings and aliases are empty. Both array and single-name component references select the stored components. Overlap checks compare both directions after removing a pattern's stars.
- AC-3: Requests accept either stock timeout spelling. Inline bodies, nonempty mappings, data-stream previews and stored options outside this slice return an explicit refusal. The existing template administration authorization protects all simulation routes.
- AC-4: The request writes nothing and uses no LIST. A warm preview reads one index marker and reads one component marker only for a template containing component references, with budgets for parsed snapshot bytes, component occurrences pattern comparisons and duplicate member checks.

- AC-7: The preview's `aliases` are the template's, components first and a later alias of a name replacing an earlier one, with `{index}` the index's name, as a create gives them ([template-aliases](../template-aliases/SPEC.md)).
- AC-5: Unprefixed settings within a definition take precedence regardless of member order. Refresh, search idle and periodic flush durations respect the stock minimums.

## Test plan

Replay ordinary template and named index previews against OpenSearch 3.10.0. Verify component precedence, settings output, a legacy overlap, missing names and request budgets using the emulator.

## References

[TransportSimulateTemplateAction](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/action/admin/indices/template/post/TransportSimulateTemplateAction.java) and [TransportSimulateIndexTemplateAction](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/action/admin/indices/template/post/TransportSimulateIndexTemplateAction.java).
