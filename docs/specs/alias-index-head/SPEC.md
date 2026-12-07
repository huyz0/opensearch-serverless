# Unnamed index alias existence

## Serves

Clients can probe the alias namespace of a concrete index with the stock HEAD route.

## Change

Register `HEAD /{index}/_alias`. Verify the concrete index using its derived descriptor key. Answer 200 for an existing index, including one with no aliases, and 404 when the index is missing. Apply the existing alias authorization and the `local` query parameter.

OpenSearch includes the length of the corresponding alias listing. Computing it here would read every alias register the descriptor hints at, with a GET and another reservation for each alias. Use a headers-only response and omit the unknown representation length, as permitted by [HTTP Semantics](https://www.rfc-editor.org/rfc/rfc9110.html#section-9.3.2).

## Acceptance criteria

- AC-1: An unnamed HEAD returns 200 for a concrete index with zero or multiple aliases and 404 for a missing index. Every response has an empty wire body.
- AC-2: The alias handler performs exactly one descriptor GET and zero other object-store operations, regardless of how many alias hints the descriptor holds. An unknown parameter is rejected before calling the handler.
- AC-3: The successful response omits Content-Length and Transfer-Encoding. The REST response API for an unknown HEAD representation length rejects use on a non-HEAD request. An explicitly allowlisted local HEAD can use the same response API.

## Test plan

Exercise the route over HTTP and compare statuses with the stock alias handler. Assert actual response bytes, the framing headers, and metered request counts. Unit-test the framing API for HEAD and non-HEAD use.

## S3 request budget

One descriptor GET in the alias handler. A request rejected before dispatch spends no descriptor GETs. Security admission has its own budget.

## Switch

This route uses the same index descriptor and authorization as the existing alias reads.

## Risks

The absence of a representation length is intentional. Listing every alias record to supply it would turn an index existence probe into a sequential fetch of unrelated metadata.
