# Security on multi-get bodies

## Intent

A normal Dashboards user can log in but cannot load its saved-object settings:
`POST /_mget` requires `all_access`. The handler currently performs no body-level
authorization. Admit the supported whole-document subset by checking the exact
`indices:data/read/mget` action on every name before document reads.

## Contract

- `GET|POST /_mget` and `GET|POST /{index}/_mget` authenticate as before. The
  existing 1 MiB body and 10,000-document bounds remain.
- Check all distinct requested names before resolving any. Resolve each name
  once using the existing resolver, then check all requested names and concrete
  alias targets together against one held policy snapshot before fetching or
  refreshing any document. Both alias and target need permission.
- Authorization is for `indices:data/read/mget`, including action-group
  expansion; a search or single-get grant cannot substitute for it. Token roles
  and the selected tenant reach the same snapshot that checks the names.
- A denied name refuses the complete batch with typed 403. A scope needing DLS,
  FLS or masking is explicitly unsupported (501), never returned unfiltered.
  Ambiguous/refused scopes remain 403. An unavailable policy is 503.
- Successful batches keep the existing item order, source filtering and
  per-item data errors. This is deliberately stricter than stock partial
  authorization: mixed authorized/denied batches return no documents.
- A secured batch with a resolution error other than the requested-name-only
  missing-index 404 is refused in full with generic typed 501. In particular,
  multi-member alias errors cannot disclose their unverified members. Security-
  off HTTP requests keep their existing per-item resolution errors.
- No new policy cache, timer, format, setting, store call or fan-out. Two cached
  policy checks per batch, independent of its number of documents/indices.
  Existing alias resolution is reused; no LIST or wildcard expansion is added.

## Acceptance criteria

- AC-1: A user with only the mget index action can read through all four route
  forms, preserving order, missing documents and source selection.
- AC-2: Any denied requested name refuses the entire batch before data access,
  including an item overriding the path default. Warm refusals add zero store
  requests and read/written bytes.
- AC-3: Alias and resolved-target permissions are required together. An alias
  cannot bypass target restrictions or combine permissions across snapshots.
- AC-4: DLS, FLS and masking cannot be bypassed with mget or `_source:false`.
  Unrestricted permission for another action cannot lift mget restrictions.
- AC-5: Tenant removal, policy updates and unavailable policy fail closed. A
  read-only global selection still permits reads. Identity-bearing requests
  without a configured body authorizer fail closed; Security-off HTTP reads retain
  their existing behavior. Identity-bearing internal calls also require the
  installed body authorizer; a principal string never bypasses it.
- AC-6: Audit-enabled body refusals produce a missing-privileges event without
  request bodies or credentials. A body-policy 503 is not misclassified as
  missing privileges. Existing admission audit behavior remains.
- AC-7: The maximum 10,000-item batch reserves its complete scratch capacity
  before allocation. Exhaustion is 429, with no leaked reservation after refusal
  or a successful maximum batch.

## Evidence

See VERIFIED.md for the official 3.10.0 image login, Home and bootstrap multi-get
observations and measured cold/warm windows. Optional API errors and incomplete
feature parity are listed explicitly. UI measurements are distinct from the
exact-zero scoped authorization budget.
