# Discover script languages and contexts

Stock OpenSearch exposes `GET /_script_language` and `GET /_script_context`. Clients use the first to find a language for a particular script and the second to inspect the method signatures of an available context.

The combined node mounts discovery on its authenticated admin surface. The response uses the stock wire shapes and names the script execution paths installed in this deployment. Java plugin engines and Java-only execution contexts need their own serverless implementation before the service can advertise them. Native Painless has a deployment switch, and discovery follows the live switch. Listing capabilities does not compile or run a script.

[OpenSearch language discovery](https://docs.opensearch.org/latest/api-reference/script-apis/get-script-language/), [OpenSearch context discovery](https://docs.opensearch.org/latest/api-reference/script-apis/get-script-contexts/), [route authorization ADR](../../adr/0051-authorization-at-the-route-by-action-table.md).

## Acceptance criteria

- AC-1: `GET /_script_language` returns `types_allowed` and `language_contexts` with `language` and `contexts` on each language. Include contexts whose matching execution path is enabled, with deterministic language and context order.
- AC-2: `GET /_script_context` returns a `contexts` array. Each object carries a `name` and a `methods` array with method names, return types and parameter type/name pairs. The registered descriptions and the language response agree about context names.
- AC-3: Both routes accept the existing common response options. An unknown endpoint parameter returns the stock unused-parameter error. The route performs no object-store operations.
- AC-4: Require `cluster:admin/script_language/get` and `cluster:admin/script_context/get` respectively. A grant on one action leaves the other unavailable to that principal.
- AC-5: The Painless switch removes Painless from the language response and removes contexts exclusive to that engine. The available expression, k-NN and Mustache capabilities remain discoverable. The combined node reports Alerting trigger and ingest contexts only for installed execution paths.
