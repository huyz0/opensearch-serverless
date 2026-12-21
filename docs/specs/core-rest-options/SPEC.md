# Bounded core REST options

## Acceptance criteria

- AC-1: Omit metadata_field from ordinary, mixed and unmapped field caps. Evaluate a single constant bool clause including negation without shard searches. Refuse additional predicates.
- AC-2: Accept false explain, rewrite and all_shards for validate query and false _source for explain. Reject modes requiring more output. Retain security checks.
- AC-3: Match named lowercase normalizer detail including UTF-16 offsets and positions over multiple texts. Reserve fixed pattern and fingerprint setup, check the fingerprint cutoff at 255 UTF-16 units and preserve pinned analyzer precedence.
- AC-4: Select and score stored term vectors from requested statistics with a bounded per-field queue. Reject unsupported filters and preserve document security.
- AC-5: Validate multi-search concurrency and prefilter hints before execution. Keep templates separate and preserve worker limits.
- AC-6: Include core metadata mapping entries and configured routing with one descriptor read and request accounting.
- AC-7: Update the remaining plan with storage and coordination prerequisites. No new storage requests, background work or dependencies.
