# Index-scoped alias existence checks

## Serves

Stock OpenSearch clients can check aliases by index with a bodyless response.

## Change

Register `HEAD /{index}/_alias/{name}` beside the existing `GET` route. Use the same literal-name lookup, query allowlist, and authorization as `GET`. An existence check reads the live alias record when the descriptor contains a matching hint.

[OpenSearch 3.10.0 routes and status selection](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/indices/RestGetAliasesAction.java#L82).

## Acceptance criteria

- AC-1: HEAD returns 200 only when the named alias belongs to the named index.
- AC-2: A missing index, missing alias, or alias that belongs only to another index returns 404. Success and failure have empty bodies.
- AC-3: HEAD uses the same query allowlist as GET. `local` is accepted, and unknown query parameters are 400.
- AC-4: An existence check with a matching hint costs two GETs, including when the hint is stale. A missing descriptor or hint costs one GET. No existence check writes or lists objects.

## Test plan

Exercise both routes over HTTP against the in-process emulator. Check their status and body, and count each S3 operation kind.

## S3 request budget

One descriptor GET, plus one alias GET for a named request whose descriptor has the matching hint.

## Switch

The method variant uses the existing alias read service and its request budget.

## Risks

A HEAD route must establish membership from the live alias record. A descriptor hint alone can survive removal of an alias.
