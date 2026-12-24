# Sequence-number fixtures (stock OpenSearch 3.10.0)

`retention-leases.java.txt`: one `name hex` line per case, the bytes `RetentionLeases.writeTo` writes for it (`empty` is `RetentionLeases.EMPTY`; `one` a peer-recovery lease; `many` three leases with non-ASCII ids and the extreme term, sequence number and timestamp). Read by `src/seqno/retention_lease_tests.rs`, which also writes them back byte for byte.

## Recording

With the 3.10.0 distribution unpacked as in `../translog/README.md`:

```bash
javac -proc:none -cp "$OS/lib/*" -d out RetentionLeaseFixtures.java
java -cp "out:$OS/lib/*" org.opensearch.index.seqno.RetentionLeaseFixtures write > retention-leases.java.txt
java -cp "out:$OS/lib/*" org.opensearch.index.seqno.RetentionLeaseFixtures read <hex>   # what Java reads
```
