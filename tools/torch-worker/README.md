# oss-torch-worker

A small program that runs one TorchScript model for the ML routes, in its own process so libtorch never links into the node ([ADR 0096](../../docs/adr/0096-torchscript-models-run-in-a-worker-process.md)).

- Own Cargo workspace (not a member of the main one); `tch` is pinned.
- Speaks the length-prefixed frame protocol of `crates/ml/src/torch_proto.rs` on stdin and stdout (the file is included, not copied).
- `scripts/torch-worker.sh` runs fmt, clippy and the tests; it finds libtorch through `$LIBTORCH` or an installed python `torch`.
- `tests/highlighter.rs` runs the real binary on `fixtures/ml-torch/model.pt`.
