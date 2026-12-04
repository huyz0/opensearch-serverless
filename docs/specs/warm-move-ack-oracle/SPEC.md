# Check every acknowledged warm-move write

The warm-move race fixture now writes a variable number of documents, up to 4000 per worker. Its old oracle still probed only IDs 0 through 39. That can report acknowledged-write loss when a worker writes more than 40 documents. Preserve the concurrent warm-move fix and all sequence-number, routing and adoption assertions.

## Acceptance criteria

- AC-1: every worker writes at least 41 documents. It retains the exit condition of at least five writes after observing the completed move, unless the existing 4000-write cap is reached. This deterministically exceeds the old oracle's range.
- AC-2: retain the exact generated document IDs beside each result and verify every acknowledged ID on the new owner through the existing realtime GET path. The existing primary-term, sequence-number and forwarded-count assertions remain.
- AC-3: observe the fixed-range oracle fail with the strengthened workload, then the complete-ID oracle pass at both existing pipeline depths. No product, format, timeout or request-budget change.
