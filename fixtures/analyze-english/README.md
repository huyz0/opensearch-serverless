# English analyzer attributes

`java-lucene-10.4.0.jsonl` was produced by `Oracle.java` with the released
Lucene10.4.0 core and analysis-common artifacts and Java21.0.13. It records
EnglishAnalyzer terms, UTF-16 offsets, types, stop-word increments and final
stream attributes. The index position gap100 is supplied explicitly; this is
a Lucene token oracle, not an OpenSearch REST observation or storage proof.

Reproduce from this directory with the two Maven Central jars on the classpath:

```sh
java --class-path lucene-core-10.4.0.jar:lucene-analysis-common-10.4.0.jar Oracle.java > java-lucene-10.4.0.jsonl
```

SHA-256 of the jars used:

- core: `8f894d211a8123938ccb9ff6827d136747e0eb6b1782ada6ac9086aa911b52e2`
- analysis-common: `8e768c9b2a3870f1fc2655181516699e719a56b9aaf8664226a11ae7d90cb4e9`

The Rust REST regression reads this checked-in output. Runtime comparison is
pending until its test is observed passing.
