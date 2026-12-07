# Refuse unsupported vector explanations before preparing vectors

The document `_explain` endpoint currently prepares top-k vectors, then refuses
their explanation. That performs an unnecessary ANN search under its fixed
explanation scratch allowance; larger query effort makes the gap worse. Reject
that unsupported query family using the existing borrowed visitor before warm
or preparation. Search with explain=true has a separate supported legacy tree.

## Acceptance criteria

- AC-1: GET/POST /index/_explain/id refuse top-k vector queries before any
  opening a cold shard, vector warming or query execution, including ef_search/rescore choices and
  the prepared bool/constant-score/dis_max/function/nested placements.
- AC-2: root radial and knn_score forms reached by the same visitor refuse
  before warming. Matched/unmatched lexical explanations retain their behavior;
  ordinary expression scripts retain the current typed400 explanation refusal.
  Percolate refusal retains priority when mixed with a vector query.
  Existing request parsing and access checks remain.
- AC-3: real HTTP and default Reader-package tests observe zero additional
  vector executions and zero cold/warm BlobStore operations/read bytes for the
  refusal. A planted old path must fail these assertions, even if its final
  unsupported HTTP status was already400.
- AC-4: the predicate borrows the bounded parsed tree without a Vec of query
  nodes or a cloned vector target. No additional effort reservation, model
  fetch, timer, store write or format is added. Earlier unsupported-error
  precedence (including cold shard lookup) is explicit; this does not add stock vector explanation parity.
- AC-5: relevant explain/search/compatibility tests, complete diff mutations,
  required local and hosted checks and actual automatic/independent review
  precede merge. The query-control feature remains a separate PR.
