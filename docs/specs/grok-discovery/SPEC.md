# Built-in Grok patterns

## Acceptance criteria

- AC-1: GET `/_ingest/processor/grok` returns the built-in processor bank
  under `patterns`. With `s=true` or bare `s` the keys are sorted.
- AC-2: Reject invalid booleans and unknown parameters with 400. Require
  `cluster:admin/ingest/processor/grok/get` when security is enabled.
- AC-3: Stream the fixed bank without reading pipeline definitions or
  touching storage. Pipeline-local overrides stay private.

[OpenSearch 3.10 action](https://github.com/opensearch-project/OpenSearch/blob/3.10/modules/ingest-common/src/main/java/org/opensearch/ingest/common/GrokProcessorGetAction.java)
