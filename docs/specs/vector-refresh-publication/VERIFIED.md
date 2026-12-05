# Verification

Historical focused evidence below was measured on13a11f56 plus this feature. The candidate is now rebased onto main4b73ce0c as2833c27a; source changes are retained, but final current-base runtime, mutation, full gate, hosted checks and automatic review remain NOT-RUN. No inherited green verdict is claimed.

The following runtime evidence qualifies predecessor `7dcc7144` (product diff retained in `a872a44b4b8622721c95eaddf4c680a432305f60`). It is historical. Replacement `840deb9feb284530a1fcb182d888425b0b002cbd` is based on main `13a11f56e61a2b9a22910e10a765fc8a76a7c481`; both independent latest-base static reviews found no blocker. Fresh runtime tests, full gate and hosted CI remain NOT-RUN.

- AC-1: `cargo test -p oss-node --all-features --test server vector_refresh_publication -- --include-ignored --nocapture` passed (one slow test,1.92s). Five refreshed vector writes occur before starting a second coordinator. Its phrase and ANN searches see all five; after an update and delete it sees exactly IDs0,2,3,4, correct updated vector source and scalar L2 score. The original tail-only early return was observed red with ordinary search503 (`/tmp/knn-vector-refresh-red.log`). The first fix incorrectly bypassed visibility waiting and the second-coordinator update/delete test returned5 rather than4; retaining grant revocation/waiting and requiring publication afterwards passed. This is normal refreshed visibility, not unpublished-vector support.
- AC-2: `cargo test -p oss-node --all-features --test tail refresh_wait -- --nocapture` passed7 tests (1.23s). Root/nested/multi-field/model selector fixtures require publication despite a confirmed tail grant; they also assert the existing everywhere wait is called. Scalar confirmed refresh retains zero operations of every kind. A second unchanged vector refresh adds zero operations. Model/nested selector coverage is not a claim of general model or nested recall parity.
- AC-3: `vector_mappings_require_publication_even_when_the_tail_confirms_visibility` asserts each operation kind: GET1,PUT2,GetRange/Head/Delete/List/Copy0 for each required publication. The root fixture actually ingests a float vector. Its repeated HTTP match_all and ANN searches each add zero operations and zero read bytes. These are in-process emulator measurements, not production S3 performance. Publication reuses the existing blob/register path and introduces no timer or LIST.

Node all-target/all-feature clippy passed (52.27s). Logs `/tmp/knn-vector-refresh-rest.log`, `-wait.log`, `-red.log` and `-clippy.log`. The decision check borrows the bounded mapping tree under the existing shard lock and allocates no heap.

No full workspace gate, hosted CI, automatic review or merge is claimed yet. Two independent final reviews found no blocking or minor issues after the cost assertions, grant-wait ordering and documentation findings were addressed. Restart/failover and acknowledged-unpublished vector search remain unqualified. The existing newest-commit source/handler are not boot-wired, and no booted opt-in capability is claimed here.

## Current-main requalification

Unpublished candidate ef0c3f50 is based on mainc8be772a. Both production writer
files and both regression test files are byte-identical to reviewed2833c27a;
the README conflict preserved both main security/mget and vector documentation.
Fresh nine-test selection (server plus tail, all ignored cases enabled) passed
in2.069s. An independent observed HNSW selection had returned503 from the
unchanged methodless boot test after refresh; this branch's same test passes.

Planting only the old confirmed-tail early return produced two real test
failures: required GET1/PUT2 publication became absent, and remote REST search
returned503 shard_behind after refreshed writes. Exit100; both failures were
observed, not compiler errors. Source was restored in a finally block; all nine
regressions then passed in1.999s. Logs:
`/tmp/knn-vector-current-main-tests.log`,
`/tmp/knn-vector-current-main-plant.log`, and
`/tmp/knn-vector-current-main-restored.log`. This is a direct normal-refresh
regression, not proof of a shared cause with the earlier warm-move assertion.

Fresh whole-diff mutations, full local gate, latest-head automatic/independent
review, hosted CI and merge/post-main verification remain pending.

Whole current-main production diff:11mutation candidates, all11caught, no
survivors, timeouts or compile-time unviable cases, in10minutes. Fresh baseline
was58s build plus2s execution. This used only Node server/tail targets and the
nine relevant oracles with ignored cases enabled. The complete unchanged
source inventory is `/tmp/knn-vector-current-main-mutants-list.txt`; log
`/tmp/knn-vector-current-main-mutants.log`. Two independent current-main
integration reviews are clear with no blocking/minor findings. Full pre-push
and hosted/automatic PR gates remain pending.
