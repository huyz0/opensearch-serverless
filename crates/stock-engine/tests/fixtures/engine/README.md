# Engine fixtures (stock OpenSearch 3.10.0)

A stock shard written by stock OpenSearch 3.10.0's `InternalEngine`, its answers, and dumps of shard directories read by Java's Lucene 10.6.0, for `tests/engine_java.rs`.

| File | What it holds |
|---|---|
| `ops.json` | 14 operations: creates, updates, a `create` conflict, `if_seq_no` conflict and match, deletes with and without routing, a delete of a missing id, external and `external_gte` versions, a flush |
| `java-results.json` | each operation's answer from a one-node rig (status, result, version, sequence number, term, or the conflict) |
| `java-written/` | the shard's `index` and `translog` directories after SIGKILL: the flush's commit (sequence numbers 0 to 6) and three operations in the translog only. `_1.fdm`, `_1.fdt` and the two `.tmp` files are a segment Java was writing when killed, kept as found: opening must ignore them |
| `java-written.java.txt` | `ShardDump` of `java-written/index`: `CheckIndex`, the commit user data (UUIDs masked), the live documents |
| `store-metadata.txt` | `StoreMetadata.java`'s listing of `java-written/index`'s commit as peer recovery sees it (`Store.MetadataSnapshot.loadMetadata`): files with length, checksum, version and hash, user data, document count, and the version an empty commit is named by |
| `rust-written.java.txt` | `ShardDump` of a shard `LocalShard` wrote from `ops.json` (`examples/write_shard.rs`); equal to `java-written.java.txt` |

## Recording

Needs the rig's 3.10.0 min distribution (`scripts/stock-rig/rig.py up` downloads it to `target/stock-rig/install/min-3.10.0`), `javac` and `java`.

```bash
python3 record.py        # rig up --nodes 1, run ops.json, kill, copy the shard, dump it, rig down
python3 record.py rust   # Rust writes ops.json; Java dumps it into rust-written.java.txt; fails if it differs
python3 record.py metadata   # StoreMetadata.java lists java-written/index into store-metadata.txt
```

The recorded files change only when a new recording replaces them; never edit them by hand.
