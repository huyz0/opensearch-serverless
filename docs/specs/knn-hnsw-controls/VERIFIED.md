# Recovery qualification — pending

The published #1716 head3156b0ba is not merge-qualified: its hosted mutation
output missed deleting `!` in `controls::check_context`, despite an operational
green conclusion. The earlier unpublished follow-up and its workspace are
unavailable after restart. Their recorded results do not qualify this candidate.
The older checkout and published refs are preserved. This isolated recovery
replays the published feature onto maina963fadb and adds only the missing
Reader-package admission regression; no earlier local feature or gate patch is
reconstructed here. Earlier sections below are historical evidence.

The standalone integration target `knn_controls_admission` exercises actual
Reader search over unchanged native float files, including descriptor-only
legacy Faiss and omitted-engine fixtures. It asserts untuned search and scalar
L2 top-three scores, qualified plain/explicit-float Lucene controls, typed400
refusal with its illegal-argument cause for unqualified controls, unchanged
execution counters on refusal, and zero warm operations of all seven store
kinds and zero read bytes. The single discoverable test isolates process-wide
counters under both nextest and ordinary cargo test. These are Reader tests,
not native Faiss codec interchange or a replacement for public REST checks.

Fresh focused feedback on3156b0ba passed one test in0.033s. The actual documented
delete-`!` fault then failed the refusal assertion (exit100,15.816s including
build); byte-exact restoration passed (exit0,14.808s including build). The
production file was restored in a finally block and hash-checked. The first
test execution exposed an incorrect wrapper expectation in the recovered test;
the assertion now checks both the shard exception and its illegal-argument
cause, matching the existing Reader entry point. Initial setup also stopped
before tests on Gradle's direct download DNS; all eight dependency-data jars
were obtained from Maven Central and checked against the pinned manifest via
the supported offline cache. Dependency pins and sources are unchanged.

Focused logs and source/argv/timing record are retained under
`.knn-evidence/feedback/admission-{baseline,delete-not-fault,restored}.log` and
`admission-fault-record.json` in the recovery workspace. A git bundle of the
published base and the unqualified source patch were saved before testing.
Fresh integrated mutation checks, REST/lifecycle checks, independent reviews,
normal full gate, automated review, required CI and exact main/post-main
verification remain pending. No merge or delivery is claimed.

Fresh default Reader mutation feedback on b13009bf passed its1,813-test baseline
but exposed two further survivors: changing either byte-specific control OR at
lines52/53 to AND. The known-failing run was interrupted for a test fix; it is
not a completed inventory. Additional admission unit cases now require the
specific byte refusal for each independent query control and mapping depth,
preserve exact-script bypass, and check mapped legacy/model/radial boundaries.
Both independent source reviews cleared the initial recovery and this focused
closure. Their only wording minor is fixed: explicit float is supported, while
non-float storage is unqualified. An optional review refinement makes the exact
script case use its actual MinScore mode. No production logic changed.

The completed default Reader admission sweep catches all18 conditions, with
zero survivors/timeouts; production source restoration is hash-verified. This
uses the four admission library tests, separately from the fresh1,815-pass/
9-skip default Reader baseline. The standalone integration also passes ordinary
cargo test with eight test threads. Reader-only HTTP passed0.276s, including
its coordinator-role refusal and unchanged no-work assertions.

The first fresh all-role selection passed263/264 and failed the small high-M
memory child's cap on a4096-byte allocation. Two isolated checks (including the
same unified features) and an unchanged264-case repeat passed; that did not
explain the failure. A safe zero-query control, doing only a25ms spin with its
heap capped at baseline, demonstrated libtest monitor interference: one of32
default-harness processes and six of32 one-thread processes rejected148/48-byte
allocations. The identical plain-main control passed32/32. This demonstrates a
measurement confound, not the original4096-byte allocation's precise stack.

The private `knn_controls_memory` example now runs the measurement as a plain
process. Its `measure()` is byte-identical to the previous test function: caps,
workloads,32-document high-M and30,000-document fixtures, graph assertions and
all six required markers are unchanged. Both independent final source reviews
clear the split. Removing the completed named helper and running ordinary
cargo test rebuilt it automatically. A fresh revised all-role REST/stock/
lifecycle selection passed264/264 in38.107s, including the heap case1.756s.
The unchanged stock replays and legacy append/merge/reopen assertions passed.

A planted one-byte cap in the actual helper failed the parent's assertion
(exit100,6.277s including build), proving the default nextest path rebuilt and
executed the changed helper and enforced its cap. Byte-exact restoration and
the same command passed (exit0,3.736s). Eight further parent processes, four at
a time, each passed all six markers in0.512–0.765s. No cap, query work, request,
byte, durability or coverage threshold was relaxed. The temporary zero-query
diagnostic was removed before this candidate.

Failed setup evidence remains retained: an invalid nextest binary selector
stopped before tests; a local command wrapper lacking stop-on-error continued
after its dirty-tree check, so that mutation attempt was explicitly stopped
and is not qualification. Subsequent orchestration uses explicit status checks
and stop-on-error. The complete clean112-candidate diff sweep, normal full push
gate, automated review, required hosted checks and main verification remain
pending. Earlier interrupted and historical mutation results do not replace it.

The fresh default-policy sweep on9eb6724e found six additional weak oracles:
the reservation qualification OR, the fixed graph-scratch left shift, and four
early-explain conditions (whole refusal, accumulation, byte guard and requested
control OR). Its completed prefix and continuation are retained, but this was
not a qualified complete sweep. Nextest's documented1:immediate shutdown was
used in the continuation after observing a failed assertion0.083s followed by
18.449s waiting for an unrelated running aggregation test. It changes only
shutdown after failure; passing baselines and mutation test scopes stay full.

The standalone Reader regression now asserts candidate-scratch deltas for
qualified versus legacy mappings and zero extra scratch for invalid dimensions.
Every qualified controlled explanation must report the specific early refusal
with zero ANN execution and unchanged warm store operations/bytes. The fast
tiny/high-connectivity graph cap is a separate default test; the original large
fixture remains a separate slow test. Both retain their original cases, caps
and four/two completion markers. No memory assertion is weakened or removed.

All six exact faults were planted individually with a fresh helper build and
the default Reader test selection (no ignored tests enabled). Each failed
exit100 in17.768–20.453s including build. Byte-exact production restoration and
the same default selection passed. The explicit selection including the large
fixture also passed all three cases in0.441s. These feedback records are under
`.knn-evidence/diagnostics/default-policy/`; a new complete exact-head sweep and
all final gates are required after committing this test-only closure.

The completed clean2420711f sweep covered all112 candidates:99 caught,
12 semantic compiler rejections and one survivor in stored ef_search parsing,
with zero timeouts. This was not a qualified pass. All12 compiler logs were
inspected: missing Default implementations or an invalid let-chain operator;
none was resource exhaustion. Source restoration and a clean tree were verified.

The mapping regression now checks explicit stored ef_search, graph-only m and
ef_construction, and both mixed parameter orders. The exact surviving equality
fault fails this test (exit100,8.708s including build), and byte-exact restoration
passes (exit0,8.537s). An initial default-feature command selected zero tests;
the recorded red/green command uses all features and the actual test leaf name.
Production code is unchanged by this closure. Records and logs are retained in
`.knn-evidence/diagnostics/metadata-effort/`. A fresh complete exact-head sweep,
the normal full gate, formal independent and automated reviews, hosted CI and
main/post-main verification remain required; none is claimed by this feedback.

# Historical integration qualification

Local replacement, not shipped. Main prerequisite #1713 is merged as f4254c78
and follow-up main deaa49c8 passed9,848tests/100skips with docs/Pages green after
#1715 corrected an unrelated task-test readiness race. The replacement was
normally rebased from47e2c3a onto deaa49c8 as b9363d7b; all42 feature-file hashes
were unchanged. No global Doc serializer or main document-explain guard change
is carried. Older qualification below describes#1691 only.

The complete112-name broader local inventory on unchanged feature code is
100caught/12compile-time-unviable, zero survivors/timeouts. It was completed
across preserved36+23+53 runs, each continuation retaining a fresh baseline.
All12 unviables were checked for semantic compiler errors (missing Default or
invalid let-chain operators), not resource exhaustion. Exact-name reconciliation
matches every candidate once. The last continuation's raw prior list printed95
rows due to duplicates; there were59 unique retained names plus53 remaining,
not95 qualified candidates. Mutation profiles do not qualify line coverage.

A real default-policy Reader-only discriminator passed its1,812-test baseline
and caught the bool-rescore dimension mutation in the existing Reader unit test.
A real Testkit-only discriminator then passed20baseline tests but MISSED removing
fixture graph configuration. This was a qualification blocker despite the
broader Node oracle catching it. A package-local physical graph/mapping
regression now passes0.037s for two nondefault configurations over1,536documents.
The native search reader is a test-only dev-dependency; production behavior is
unchanged. Its initial compile lacked HnswGraphView, and its first256-document
fixture had no physical graph under the native writer's heuristic; both setup
failures are retained. The final test asserts actual graph presence/connectivity
and mapping parameters. The complete actual default-policy Testkit rerun on
4dc71d3c passed all10candidates:9caught/1semantic compiler-unviable, zero
survivors/timeouts, in20s including its fresh21-test baseline. In particular,
removing configure() now fails the physical graph connectivity assertion.
Testkit all-target clippy passed29s. Both narrow independent closure reviews
are clear with no blocking/minor findings. Fresh full normal push,
automated/hosted review, merge and main verification remain pending.

Both final committed source reviews cleared47e2c3a with no blockers; one minor
stale-base evidence header is corrected here. The new fixture-scope regression
received narrow independent closure at4dc71d3c from both reviewers, with no
blocking/minor findings. These source reviews are separate from actual automated
PR review and required hosted checks.

Current feedback:78 focused Reader cases passed0.221s; the explicitly selected
allocator-limit case passed0.535s. All93 selected Node k-NN/HNSW cases, including
ignored lifecycle cases, passed10.750s. Five compatibility replays passed0.267s,
including all32 unchanged Lucene query-option observations with the deliberate
radial-rescore refusal named; Faiss-create refusal keeps dependent searches
NOT-RUN. Both first independent source reviews are clear after correcting the
historical radial fixture and documenting receiving-node rollout limitations.
Default Reader-only HTTP qualification passed0.152s; the all-role HTTP rerun passed0.174s. The first default-only run exposed a test assumption that hybrid had a coordinator; role-specific typed501 and zero-work assertions now preserve that existing refusal while coordinator-enabled429/400/200 and cost oracles remain intact.

Failed setup evidence is retained: the first Node compile hit a borrowed-buffer
conflict in the new descriptor-reconstruction helper, corrected by a separate
bounded update buffer. Its first runtime pass had90/93 passing, with3 startup
searches returning503 before writer recovery. Existing main's flat reopen case
already requires realtime GET to recover its saved writer. The new historical
fixtures now verify native untuned ID/score before stopping, and require a
successful realtime GET with exact source before testing reopened queries.
The3 isolated cases then passed4.336s; the complete93 rerun passed as above.
No query status, numerical oracle, retry policy, memory/store budget or product
source was relaxed. No Faiss native-file interoperability is claimed. The module-size check caught the expanded513-line public-controls test module; radial legacy/default checks were split along that concern into the existing legacy-controls module. Both isolated checks passed0.876s after the move; no module limit was raised.

Logs: /tmp/knn-hnsw-main-reader-feedback.log,
/tmp/knn-hnsw-main-reader-peak-feedback.log,
/tmp/knn-hnsw-main-node-feedback.log (compile failure),
/tmp/knn-hnsw-main-node-feedback-rerun.log (3 runtime setup failures),
/tmp/knn-hnsw-main-history-recovery.log,
/tmp/knn-hnsw-main-node-final-feedback.log,
/tmp/knn-hnsw-main-compat-feedback.log,
/tmp/knn-hnsw-main-default-node-feedback.log (initial role-assumption failure),
/tmp/knn-hnsw-main-default-node-rerun.log,
/tmp/knn-hnsw-main-all-role-http.log.

# Verification

This record captures source qualification on main36841f6c plus feature4a2c9a9d and follow-upaf057547. Lucene Rust remains pinned75f1e4d. Required exact-head full local/hosted checks, automated review and merge/post-merge evidence are recorded in the associated PR; this pre-push record does not claim those outcomes.

- AC-1: `cargo nextest run -p oss-node -p oss-reader --all-features --test knn_hnsw_controls --test knn_controls_peak --test server` with the HNSW-control expression and `--run-ignored all` passed7tests. The1536x8-dimensional low-connectivity HTTP corpus and eight probes distinguish shallow/deep effort against independent scalar exact L2 IDs/scores. Final k remains independent; boolean/object rescore, filters, nesting and10000/10001/i32MAX are covered. Shallow nested scores equal an actual child score; deeper effort must select the exact best child. A candidates=k plant failed the deep-vs-exact assertion; restored source passed.
- AC-2: `hnsw_controls_reserve_hybrid_filters_and_refuse_unsupported_options_before_running` uses the same shared HTTP/shard budget arrangement as boot. The original256KiB/16MiB limits remain. Unsupported implicit/Faiss/typed/encoded/mode/other-method controls return400 under both pools before vector execution; a16000-component dimension mismatch returns400 under a1MiB pool without candidate reservation. Controlled Lucene explain requests refuse before ordinary/bool/hybrid preparation. Isolated counters, every BlobStore operation and read-byte deltas are asserted. Untuned searches and default mapping serialization are checked. Malformed stored method/parameters preserve sibling metadata; model/type provenance cannot acquire the plain-Lucene qualification marker.
- AC-3: `the_candidate_limit_fits_the_bytes_reserved_before_search` enforces child-process allocation caps. The30000x32-dimensional/two-segment/depth10000 cases fit2308568bytes ordinary and2314568hybrid. Those cases qualify exhaustive-fallback candidate queues; their explicit m2/beam4 configuration is verified against persisted graph metadata after query measurement. A valid32-doc/M512 native-codec graph asserts graph presence and graph-walk selection, fitting34188ordinary/34788hybrid bytes with and without a filter. Removing max-M scratch produced an8192-byte allocation failure in the tiny child while the large case still passed. Restored source passed. The32KiB scratch is a supported-max-M allowance, with no raised request/byte assertion or allocator ceiling. Warm successful/refused HTTP calls assert zero extra operations of every kind and zero read bytes.

Expanded current-base qualification used `cargo nextest run -p oss-node -p oss-reader -p oss-doc -p oss-compat --all-features --lib --test server --test knn_hnsw_controls --test knn_controls_peak --test knn_engines --test knn_mapping --test node_cluster`, selecting mapping/k-NN regressions with `--run-ignored all`:188tests passed/3720not selected in4.212s. Logs: `/tmp/knn-hnsw-survivor-regressions.log`.

The unchanged stock fixtures replay32Lucene steps and24Faiss search/setup steps. Six named stock200/Rust400 differences remain explicit: five Faiss tuning requests and Lucene radial rescore. Seven parser-error positions vary because replay sorts JSON keys; the target separately asserts identical error text after stripping numeric locations, while error types remain compared. Recorded requests/responses are not rewritten. The earlier73-test parser/metadata/engine/fixture run passed in0.230s.

Whole-diff mutation qualification covers all114mutants in the final inventory:102caught,12compile-time unviable,0survivors. The first118-mutant pass took51minutes (96caught/10missed/12unviable) and was not green. Existing mapping tests and new admission/metadata/persisted-graph regressions addressed the findings; redundant reservation guards were removed in favor of the stored qualification marker. The fresh188-test baseline passed, then all8remaining/new mutations were caught in4minutes. Exact-name reconciliation matches every final inventory entry:94retained caught +8fresh caught +12retained unviable. Compiler constraints explain the unviable cases; no storage-exhaustion outcome is counted. Logs: `/tmp/knn-hnsw-final-mutants.log`, with first-pass diagnostics retained separately. Mutation profiles do not qualify line coverage; the full gate must collect fresh evidence.

Two independent final source/design reviews cleared the qualification-marker simplification and added tests with no blocking/minor findings. Earlier reviews prompted explicit provenance, early explanation refusal and max-M scratch. An earlier HTTP fixture lacked the shard request pool and its hybrid429 was discarded; current tests share the production budget. The radial and shallow-nested positive oracles were corrected to independent scalar expectations before final qualification.

Local Linux lacks userfaultfd, so physical demand-paged cold-vector behavior remains hosted-capability qualification. The tiny graph is a valid native-codec reader fixture because flush heuristics omit tiny graphs; it is not a fresh32-doc production flush or Java interoperability proof. No general recall, quantized/PQ reranking, stock on_disk, native Faiss file/model interchange, extended IVF/disk ANN or unpublished vector-search claim is made. Alias rewriting/refusals remain separate candidates.

Final lint feedback: the first full pre-push attempt stopped before push on three unchecked slice-arithmetic expressions in a new HTTP oracle. Replaced them with checked chunk selection; focused server clippy passed and all3affected HTTP regressions passed in1.801s. Library source and the114-mutant inventory are unchanged. The full pre-push gate must run again on the resulting head.

## Reader-package explain follow-up

Hosted code job145593627545 on b0fd9786 returned green but reported two
MISSED `knn::explain::serves` mutations before its existing external budget
expired. This was a merge blocker. The complete local qualification included
Node/Doc/compatibility packages; hosted mutations test only the changed package.
The original local result was valid for that broader scope.

Default Reader integration tests now execute actual searches on untouched native
Lucene files, with only the descriptor's historical engine label varied. They
compare stock-recorded explanation descriptions/tree shape and independently
computed squared-L2 scores, and require filtered, boosted, radial and Lucene
explanations to refuse. Ordinary searches for those shapes succeed first.
Warm explain/refusal adds zero of each of the seven BlobStore operations and
zero read bytes. Both tests passed in0.016s. Two independent focused test-strength
reviews cleared the fix; no production code or mutation budget was changed.

Fresh `cargo mutants -p oss-reader --all-features --in-diff <whole-diff>
--re serves --in-place --baseline run --test-tool nextest --timeout60
--cargo-arg=--test=it -- -E test(knn_explain) --no-tests fail` tested only this
Reader oracle: baseline passed, all3 relevant candidates caught in48s, no
survivors/timeouts/unviable cases. This includes both hosted survivors.
Logs: `/tmp/knn-reader-explain-tests.log` and
`/tmp/knn-hnsw-reader-explain-mutants.log`. The114-entry production inventory
is unchanged; all other prior outcomes remain scoped as above. Latest-head
full local gate, automated review and hosted qualification remain required
before merge and are recorded in the PR.

## Manifest integration

Merging native English exposed an append-only conflict between explicit Node
test registrations. The HNSW registration is redundant: Cargo auto-discovers
`tests/knn_hnsw_controls.rs`. Removing that entry retains the same test target
(`cargo metadata --no-deps` verified name/kind/source path) and permits a normal
follow-up push without rewriting branch history. The latest full gate and hosted
CI must requalify this manifest revision; the previous11e71690 gate passed all
9792 tests without retry at95.13%lines in1300s.
