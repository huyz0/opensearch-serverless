# Deployment mapping and settings reads

Serve the OpenSearch 3.10.0 mapping and settings paths that omit the index from the URL. Read the same descriptor data as the named-index metadata endpoints.

## Acceptance criteria

- AC-1: Register `GET /_mapping`, `GET /_mappings`, `GET /_mapping/field/{fields}`, `GET /_settings` and `GET /_settings/{name}`. Apply the deployment-wide route authorization before reading the catalog. Honor the stock `index` query selector and path precedence for `fields` and `name`.
- AC-2: Apply stock index expansion and error contracts for literal names, aliases, data streams, comma lists, wildcards and hidden indices. Validate Boolean options and time hints before storage reads. Refuse query parameters the corresponding stock route does not accept.
- AC-3: Return per-index mapping, field mapping and settings envelopes. Preserve the distinct field-mapping 404 with an empty object when an explicit selection resolves nothing under `ignore_unavailable`. Support nested and flat settings, name projection, registered settings defaults, and display dates and versions when `human` is present. A metadata block rejects mapping and settings reads and omits a blocked index from field mapping.
- AC-4: Reuse the bounded deployment descriptor reader. Bound descriptor candidates and aggregate JSON before allocation. Concrete selectors use derived keys, and wildcard discovery lists one bounded page and keeps only candidate identities. The render round reads selected identities by key and checks their UUID. These requests make no segment reads or writes.
