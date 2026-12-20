# Core document reads

## Acceptance criteria

- AC-1: On a mapping with `_routing.required`, a stored document read through
  `_explain` or `_termvectors` without routing returns 400
  `routing_missing_exception`. A multi request reports the error per item.
  Supplying routing still selects the document.
- AC-2: Malformed term vector boolean URL parameters fail with 400 on both
  single and multi requests. Existing explicit true and false values work.
- AC-3: Read the flag while parsing the existing mapping. No new catalog
  scans, per-document metadata calls or background work.
- AC-4: Both term vector APIs accept `termStatistics` and `fieldStatistics`
  on the URL. The snake_case variants take precedence.
- AC-5: A single-index path alias on either term vector route returns the
  concrete index. Multi items still obey the original path authorization.
