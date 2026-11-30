# ml-local fixtures

Stock ml-commons' own answers for a tiny BERT text-embedding model, carried from
lucene-rust's `fixtures/ml` (the rev `Cargo.toml` pins for `lucene-ml`):

- `tiny-bert.zip`: `model.onnx` (`fixtures/ml/tiny-bert.onnx`) and `tokenizer.json`
  (`fixtures/ml/tokenizer.json`), the layout a stock model file has.
- `expected.json`: the first five of `fixtures/ml/expected.json`'s texts (the long one
  left out) and, for `tiny-bert` with `mean` pooling, each case's vectors. They were
  produced by the golden-vector script in the lucene-rust repository with the stock model translators.

Regenerate: copy those files from lucene-rust and zip the two model files as above.

- `tiny-sparse.zip` and `tiny-cross-encoder.zip`: the same layout for a sparse-encoding and a
  cross-encoder model (`fixtures/ml/tiny-sparse.onnx`, `fixtures/ml/tiny-cross-encoder.onnx`).
- `expected-more.json`: the same five texts with stock's sparse vectors (by token and by id)
  and cross-encoder scores for the query in it.
