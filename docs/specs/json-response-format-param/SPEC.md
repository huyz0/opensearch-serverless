# Shared JSON response format parameter

OpenSearch consumes the format query parameter when constructing a REST response. The JSON default is used for json, an empty value, or an unrecognized format without a recognized Accept or request Content-Type.

## Acceptance criteria

- AC-1: A route that uses the shared JSON response accepts JSON, case-insensitive spellings of JSON, and empty or unrecognized format values. Its handler receives its other query parameters and sends the same JSON as without format.
- AC-2: A route that declares its own format handling still controls its response. The shared layer returns an explicit unsupported response for YAML, CBOR, and Smile on routes that do not provide encoders for those formats.
- AC-3: Strict checking still rejects unused query parameters and suggests recognized parameter names. A request refused by the shared response format check does not run its handler.

The alternative response encoders and negotiation for recognized Accept and request Content-Type values belong in the shared response layer. This change covers the JSON fallback and leaves route-specific format negotiation intact.

[OpenSearch 3.10 AbstractRestChannel](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/AbstractRestChannel.java).
