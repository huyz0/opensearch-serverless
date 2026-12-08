# Count request query source

OpenSearch 3.10.0's `RestCountAction.prepareRequest` reads the URL query family only when the request has no content. `RestActions.urlParamsToQueryBuilder` consumes its companion parameters only with `q`. `BaseRestHandler.handleRequest` rejects the parameters left over after either step. The cat count action uses the same rules.

## Acceptance criteria

- AC-1: With no request content, `q` and its companions still build the URL query. An explicit zero-length body behaves the same way.
- AC-2: A nonempty body, including `{}` or whitespace, combined with any of `q`, `df`, `default_operator`, `analyzer`, `analyze_wildcard` or `lenient`, answers 400 `illegal_argument_exception` and names the rejected parameters in stock order.
- AC-3: With no request content and no `q`, a companion parameter answers the same unrecognized-parameter error. The shared cat count path applies the same conditional check.
- AC-4: Request content is determined from the streamed body, including chunked and compressed requests. The change adds no object-store requests.
- AC-5: Rejected requests list unknown and unconsumed names together. A bad URL query family is rejected before opening targets or fetching documents named in a body query.

## Evidence plan

Exercise both methods on the node's HTTP handler and compare the status, type and reason against a stock 3.10.0 node. Use a raw HTTP request to distinguish a chunked empty body from a chunked JSON object. Re-run the standalone cat count and URI-query suites.

## S3 and memory

Reuse the existing streamed body, with at most `max_query_params` names in the rejection set. The count plan and the object-store requests it makes stay the same.
