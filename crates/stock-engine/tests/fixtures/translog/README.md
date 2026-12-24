# Translog fixtures (stock OpenSearch 3.10.0)

Directories written by stock OpenSearch 3.10.0's `LocalTranslog`, and each one's dump (`<name>.java.txt`): its files as `Checkpoint.read` and `TranslogHeader.read` see them, then the operations a freshly opened translog's `newSnapshot()` returns, or the exception it throws. `TranslogFixtures.java` writes and dumps them; its scenarios are `oneGen` and `multiGen`, plus three damaged copies.

| Directory | What it holds |
|---|---|
| `one-gen` | the empty generation `createEmptyTranslog` makes, then one generation with index (routing, non-ASCII id, auto-generated id timestamp), delete (with and without routing), no-op and a 2 KB source |
| `multi-gen` | three term-1 generations, a roll to term 2, `trimOperations(2, 5)`, a re-written seq# 3, and the first generation trimmed away (`minTranslogGeneration` 3) |
| `torn-tail` | `one-gen` with one whole operation and half of another appended past the checkpoint's offset |
| `damaged-checkpoint` | `one-gen` with one bit of `translog.ckp` flipped |
| `damaged-operation` | `one-gen` with one bit flipped inside the first operation |
| `rust-written` | written by `oss-stock-engine` (`tests/translog_java.rs`), dumped by Java (`rust-written.java.txt`) |

## Recording

```bash
curl -O https://artifacts.opensearch.org/releases/core/opensearch/3.10.0/opensearch-min-3.10.0-linux-x64.tar.gz
# sha512 aa20d9807dbec847c2be6295451609c5aafd41f1e8693367df6bc17904888813acb58b5bbe7f2ff9e8122cf0c4f9ec22fe89addc4501485c1a0af771c6d3634a
tar xzf opensearch-min-3.10.0-linux-x64.tar.gz
OS=$PWD/opensearch-3.10.0
javac -proc:none -cp "$OS/lib/*" -d out TranslogFixtures.java
java -cp "out:$OS/lib/*" org.opensearch.index.translog.TranslogFixtures write rec   # the Java-written directories
java -cp "out:$OS/lib/*" org.opensearch.index.translog.TranslogFixtures dump rust-written > rust-written.java.txt
```

Two runs of `write` give identical bytes: the scenarios fix the translog UUID and every value.
