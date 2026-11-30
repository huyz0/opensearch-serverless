# 0096: TorchScript models run in a worker process

**Status:** Proposed

## Context

ML Commons registers TorchScript models (the sentence-highlighting `QUESTION_ANSWERING` model, and TorchScript forms of the embedding and similarity functions). `lucene-ml` reads and prepares their inputs and outputs but leaves the forward call to the caller over libtorch (its `TorchScript` trait). libtorch is a C++ library of about 200 MB: Rust reaches it through the `tch` crate, whose build script needs libtorch's headers and whose binary links libtorch at load time.

Forces: CI, `scripts/gate.sh` and the coverage and mutation sweeps all build with `--all-features`, so a libtorch dependency anywhere in the workspace's feature graph would make every build need libtorch, and every test binary that links it fail to start without it on the loader path. `unsafe` is allowed only the guaranteed-safe way ([ADR 0009](0009-unsafe-when-guaranteed-safe.md)), which rules out a hand-written C++ shim opened by dlopen. Bounded memory ([ADR 0004](0004-bounded-memory-and-streaming.md)): a model is charged to the `models` pool before it loads.

## Decision

A TorchScript model runs in **a worker process**: a small separate program, `oss-torch-worker`, in its own Cargo workspace under `tools/torch-worker/` (not a member of the main workspace, so no main build touches `tch` or libtorch), built by a script of its own and by one CI job that runs only when the worker, `crates/ml` or the ML routes change.

- **Enabling:** `OSS_ML_TORCH_WORKER` names the worker binary. Absent, a TorchScript model registers but its deploy answers 400 saying so, as ONNX does without its runtime. No other switch: with the path unset nothing runs, so there is nothing to measure.
- **Lifecycle:** deploy starts one worker for the model and loads the model file into it (the file is assembled from its chunks as ONNX models are, then removed); undeploy and node shutdown close its stdin, which ends it; a worker that dies or answers late (30 s a call) is killed and the predict answers 500, and the next deploy starts a new one. One worker a deployed model, at most `max_models` (8).
- **Protocol:** length-prefixed binary frames on stdin and stdout, versioned by a first handshake frame: `load(path)` answers ok or an error text, `forward(inputs)` carries int64 tensors by name and answers tensors (int64 or float32) with their shapes. No JSON, no sockets, no network.
- **Memory:** the model's charge to the `models` pool is unchanged (the file's bytes times the provisional factor); the worker's own resident size is outside the node's pools, bounded by the model and its inputs, which the node bounds (`token_max_length`, 128 texts). The worker is started with an address-space limit of twice the model's charge plus 512 MiB.
- **Requests:** none. Worker calls are local; the S3 pattern is unchanged.

Alternatives rejected: **`tch` in the node behind a Cargo feature** (CI's `--all-features` enables it everywhere, and it adds libtorch to every test binary's load); **a C++ shim opened with dlopen** (hand-written unsafe, C++ build in the tree, and still libtorch in the node's address space); **converting TorchScript to ONNX** (not generally possible, and stock users register TorchScript); **no TorchScript** (the highlighter, which only ships as TorchScript, is the one stock model of its kind).

## Consequences

- Easier: the main workspace builds and tests without libtorch; a libtorch crash or leak is contained and killed; the same worker can later serve any TorchScript function.
- Harder: one more build artifact and CI job; a process a model, so a deployed TorchScript model costs an operating-system process; a predict adds a local pipe round trip.
- Rules out: libtorch linked into the node.
