# Verification

Baseline diagnostic on origin/main 28af1251 plus the unrelated cache-route fix:
9,688 tests run, 9,681 passed and seven failed. Five percolator search-phase
counts were zero against demand-paging budgets of one or two; the response
fetch test saw zero rounds against three; the resident-page test required a
pager. A direct syscall probe returned EPERM both inside and outside the
command sandbox. The 1,023-term failure also reproduced in isolation.

- AC-1: `cargo llvm-cov nextest --no-report -p oss-node --all-features --test percolate_budget --test resident_pages --test-threads 2` passed all seven node tests, including
  all five percolator cost fixtures. Six independently built eager opens each
  measured 2 GETs, 5 ranged GETs, zero other operations and 4,680,877 fetched
  bytes. Search added zero operations or bytes. The final assertions pin every
  operation kind and bound fetched bytes to 4–5 MiB.
- AC-2: `the_hits_of_each_segment_are_fetched_in_the_segments_own_round` retains demand-paging budgets and exact assertions.
  Forced eager mode runs on every host; demand mode also runs where available.
  The response-fetch regression validates all 250 hits, including sources from
  each segment. This host cannot verify demand-paging reads or resident pages;
  the PR's hosted tests must establish that path.
- AC-3: `run::a_bound_holds_resident_pages_and_forces_refaults_and_answers_are_unchanged`
  passed over HTTP in fallback mode, comparing searches with the setting off
  and on and confirming the resident-page report is absent.
- AC-4: `the_hits_of_each_segment_are_fetched_in_the_segments_own_round` was
  also run with the hosted requirement flag. It refused this unsupported host
  with exit 101 and the expected userfaultfd requirement message; it cannot
  silently qualify hosted CI using only fallback. Production code and demand
  budgets are unchanged; no test is ignored or removed and no threshold lowered.
