# Verification

- AC-1: `scripts/knn-template-migration-test.py` covers explicit and default HNSW, nested and byte field translation, metadata preservation, and idempotence.
- AC-2: `scripts/knn-template-migration-test.py` checks blocked inputs, the location and reason, and the absence of a candidate when any field is blocked.
- AC-3: `scripts/knn-template-migration-test.py` exercises exit codes 0, 1 and 2. The CLI imports no networking library and reads only local input.
- AC-4: `docs/how-to/migrate-knn-templates.md` describes preflight, reindex, validation, alias cutover and rollback.
- AC-5: `scripts/knn-template-migration-test.py` replayed stock OpenSearch 3.10.0 with k-NN 3.10.0.0 create-index bodies for explicit false, `doc_values: false`, and omitted `index.knn`. It retained the exact-only field mapping, made the omitted setting explicit, and withheld incompatible candidates.
