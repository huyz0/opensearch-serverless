# Qualify cost and resident-page tests on both paging paths

The selected managed Linux host refuses `userfaultfd` with EPERM, inside and
outside the command sandbox. The pinned engine therefore reads files whole at
open, as documented by [ADR 0014](../../adr/0014-open-indexes-pool.md).
Existing percolator tests pin search-phase requests after open but assume demand
paging. They fail on the documented fallback because the reads occurred earlier.
The resident-page integration test also assumes the pager exists, although its
served contract explicitly describes the unavailable-pager fallback.

Qualify both paths without changing production behavior, skipping product
assertions, relaxing demand-paging budgets, or changing kernel security policy.
This is infrastructure evidence for the vector work, not qualification of disk
ANN range reads or memory bounds on a host that cannot provide them.

## Acceptance criteria

- AC-1: every percolator cost fixture explicitly exercises eager mode on all
  hosts. Search then makes exactly zero operations of every kind and transfers
  zero bytes; the cold open's operation kinds and bounded fetched bytes are
  asserted separately. Zero search-phase reads are not called an end-to-end
  saving.
- AC-2: where demand paging is available, the same fixtures also exercise that
  mode with their existing exact request and round-trip budgets unchanged.
  Both modes retain the expected matches and slot behavior. The multi-segment
  response-fetch test also exercises eager mode, retaining its three-round
  assertion only for demand paging and verifying all 250 returned hits in both.
- AC-3: where the pager is unavailable, the resident-page integration test
  exercises cold public HTTP search with the setting off and on, compares the
  answers, and confirms the documented absence of a resident-page report.
  Where available, retain the resident/refault/eviction assertions.
- AC-4: keep thresholds, ignored-test rules, production defaults and
  implementation unchanged. CI sets a test-only requirement flag so
  unavailable demand paging fails instead of silently qualifying only fallback.

## Verification

Run the local gate on the selected host and establish the available-pager path
in hosted CI before merging. An expected refusal under the test-only requirement
flag proves an unsupported host cannot satisfy hosted qualification.
