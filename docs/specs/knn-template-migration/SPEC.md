# Offline k-NN template migration report

Given stock OpenSearch 3.10.0 index settings and mappings, suggest explicit Lucene HNSW mappings for a supported subset. The operator supplies the effective template from the stock simulate API or a resolved create-index body.

## Acceptance criteria

- AC-1: Report explicit Faiss HNSW, explicit HNSW with an omitted engine, and methodless float or byte fields as changes. Preserve dimension, metric, supported construction parameters, unrelated settings and aliases, and field order. Process nested fields.
- AC-2: Identify fields needing manual work, including stock encoders, compression, disk mode, models, unsupported engines, exact-only settings and dynamic vector templates, vector multi-fields and unresolved dynamic field types. Report the location and reason. A blocker anywhere withholds the candidate body.
- AC-3: Run from local JSON using the Python standard library. Write a JSON report to stdout. Exit 0 with a candidate, 1 for migration blockers, or 2 for invalid input. Perform zero network or S3 operations.
- AC-4: Provide a cutover example using a new index, reindex, query validation and an alias switch. Explain that score and recall can change across engines and that writes after a cutover need reconciliation before a rollback.
