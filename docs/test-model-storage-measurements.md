# Large-model storage test measurements

Measured on 2026-12-05 from `4b73ce0c8482db7355a3a5de2a994dd21a97c44a`, independently of the anomaly optimization in PR #1683. Current open product work was on snapshot routes; published k-NN control branches left this large-model case unchanged. No production training, storage, search or budget code changes.

## Workload and retained coverage

`knn_models_train::a_blob_over_a_mebibyte_is_its_own_object_and_a_delete_removes_it` exercises the real asynchronous training route, serialization, external-object placement, metadata, readback and deletion over the emulator. Its `Wide` sampler was already a deterministic fixture; a serialized prebuilt model would bypass part of this integration. Instead, change the model's geometry:

| Input | Original | New |
|---|---:|---:|
| Dimensions | 4096 | 8192 |
| Centroids | 64 | 32 |
| Sample rows | 2600 | 1300 |
| Input floats | 10,649,600 | 10,649,600 |
| Input rows per centroid | 40.625 | 40.625 |
| Centroid floats | 262,144 | 262,144 |
| Encoded blob bytes | 1,048,604 | 1,048,604 |
| Bytes past the inline bound | 28 | 28 |

Both dimensions are below the existing 16,000 limit. Fewer centroids reduce clustering work while preserving the exact storage boundary, input float count and above-minimum points per centroid. The 256 MiB training pool, sampler, seed, method, nprobes and 120-second readiness bound remain. This is a storage lifecycle test, not a training-quality benchmark; the trainer's numerical tests remain. A new small-dimension route case also trains and parses 64 real centroids, preserving that parameter coverage at a measured 0.083 s.

All original assertions remain. New assertions pin the exact blob length, pass the result through the real `load_blob` consumer, verify parsed shape and metadata CRC, and check released read buffers. The original case only checked that CRC metadata was numeric; the new consumer check closes that lifecycle gap. A control using the original geometry received these same stronger assertions before comparison.

Readback uses exactly three GETs (marker, document, blob). Deletion uses exactly three GETs, one PUT and two DELETEs; its following HEAD confirms absence. Including fixture descriptor creation and replacement of the training document, the whole scenario uses seven PUTs, three DELETEs and zero LISTs. Polling GET totals vary with training duration and are excluded from fixed phase deltas. The extra readback probe adds three test-side GETs; production requests and all existing budgets are unchanged.

## Repeated timings

Linux x86-64, four-CPU quota, 16 GiB memory limit, Rust 1.97.1, nextest 0.9.152, configured x86-64-v3 target. All geometry comparisons used the same existing Cargo profile, toolchain, features and target directory, with `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_PROFILE_TEST_STRIP=symbols` and `CARGO_INCREMENTAL=0`. No local build or test workload ran concurrently. Compiler work completed before the timed case runs. CPU is combined user/system process-tree time, including the trainer's threads, not nextest's overlapping wall durations.

The original unmodified test took 8.655/7.921/8.011 s under nextest, with command CPU 25.863/23.339/23.688 s. With the stronger assertions on both geometries:

| Sample | Original case wall | New case wall | Original command wall / CPU | New command wall / CPU |
|---|---:|---:|---:|---:|
| 1 | 9.704 s | 7.924 s | 10.807 / 29.407 s | 8.519 / 20.563 s |
| 2 | 8.880 s | 7.333 s | 9.491 / 27.006 s | 8.284 / 18.939 s |
| 3 | 8.278 s | 7.367 s | 8.861 / 24.014 s | 7.967 / 18.508 s |

Shared-host variation is visible. To check the direction of the change, preserve the two compiled test executables with source/binary hashes and run their exact libtest case in alternating pairs: old/new, new/old, old/new. These diagnostic runs omit Cargo/nextest startup and are not qualification or reuse of a green verdict:

| Pair | Original wall / CPU | New wall / CPU | Wall saved | CPU saved |
|---|---:|---:|---:|---:|
| 1 | 8.431 / 24.111 s | 7.634 / 18.369 s | 0.797 s | 5.742 s |
| 2 | 8.178 / 23.819 s | 7.371 / 17.344 s | 0.807 s | 6.475 s |
| 3 | 7.695 / 21.824 s | 6.919 / 15.679 s | 0.776 s | 6.145 s |

Each pair saves about 10% wall and 24–28% CPU for this case. This is not a measured full-suite critical-path gain: hosted tests compete for CPUs, and the longest case is not necessarily the last to finish. Earlier warm hosted observations of this test ranged from 38 to 67 s and are not comparable isolated before/after samples.

After extracting the shared readback helper and adding the cheap 64-centroid case, final isolated nextest runs took 6.869/6.792/6.830 s, with command wall 7.694/7.457/7.367 s and CPU 16.637/16.039/16.335 s. These later samples are not paired with a new baseline. The documented focused helper passed all eight training-route tests and selected lint; its 1084 unselected tests were not qualification.

Reproduce with the same environment in separate checkouts. For the original control, change only the large case's geometry back to 4096 dimensions, 64 centroids and 2600 rows, keeping the stronger assertions. Keep the target/profile inputs fixed and build before timing:

```bash
cargo nextest run --profile ci --locked --all-features -p oss-node --test server \
  -E 'test(knn_models_train::a_blob_over_a_mebibyte)' --no-run
for sample in 1 2 3; do
  time cargo nextest run --profile ci --locked --all-features -p oss-node --test server \
    -E 'test(knn_models_train::a_blob_over_a_mebibyte)'
done
```

## Rejected alternatives and failures

A diagnostic measured original sampler construction at 91 ms, so precomputing its vectors has little upside. Replacing the trained blob with a serialized fixture would lose the training-to-external-object wiring check or require another integration path; the geometry change retains it directly.

The existing test profile left `lucene-faiss` at optimization level 0. A separate experiment applied level 2, retaining the original geometry, stronger assertions, debug assertions, overflow checks and target flags. Three case walls were 8.883/8.408/8.728 s at level 0 and 7.493/7.263/7.005 s at level 2. Command CPU was 26.289/24.481/25.971 s versus 25.100/25.612/23.833 s: only a 3.4% median CPU change, with visible wall/CPU variability.

The first profile transition rebuilt Faiss and dependent engine crates in 129.176 s wall / 424.548 s CPU. The ordinary test edit before it rebuilt in 18.904 s; these are different rebuild scopes, not matched cold-cache benchmarks. Warm no-run commands were 0.599/0.575 s. The model blobs were byte-identical (1,048,604 bytes, SHA-256 `5ce537ceb6b170960d8d3fa7ddef0d962efba23feb108ba812dc27f2506d5950`). That does not establish a worthwhile net build/runtime improvement, so no profile or cache change is retained. A from-empty-machine or fully cold dependency comparison remains unverified.

Temporary production regressions were planted separately through the actual `cargo nextest` caller on both strengthened geometries. Omitting the external upload failed the same object-presence assertion; publishing an incorrect metadata CRC failed the real consumer with `a model's object is not the one its document names`; omitting external-object deletion failed `object stays`. All six runs exited 100. Restored code passed. The original CRC-presence-only assertion is not claimed to have caught the CRC mismatch.

Full local qualification, hosted runner capability assertions and independent review belong to the final PR revision. No test is removed, no timeout or observation window is shortened, and no coverage floor, mutation scope, budget, required gate or protection changes. Cache verdicts are not reused. Windows/macOS timings and full-suite savings remain unverified.

## Current-main extraction

The model-only change was extracted from PR #1686 onto main `b4181914fd4797c6181641a83797462010373435`, after #1701 corrected the separate fanout fixture. The training test file is byte-identical to #1686 head `74f3c183`; the current-main training test and the production training, model-blob, and format modules had no intervening changes from the original measurement inputs. The repeated timings and six planted-regression results above remain historical measurements, not new current-main qualification. The original and strengthened geometry controls retain their distinct source and artifact evidence.

No fanout test, selector unit, spec evidence or fanout measurement report is included here. Main retains #1701's exact setting-default assertion and relative real-dispatch assertions. Its existing 1/8/64 integration is unchanged. The additional selector states explored in #1686 are not needed for this model optimization and are left out; no test that was on main is removed. Final local/hosted qualification and independent review must name this extracted revision.
