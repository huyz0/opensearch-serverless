# Zstd stored fields

Index creation and templates already validate and store `index.codec`. When the value is `zstd` or `zstd_no_dict`, initialize the shard writer with the corresponding OpenSearch custom-codecs implementation in Lucene Rust. Both use level 3, OpenSearch's default. A custom `index.codec.compression_level` remains unsupported. `best_compression` and `zlib` select Lucene104's BEST_COMPRESSION mode (DEFLATE), matching the stock aliases. `default` and `lz4` use LZ4.

The same descriptor selection applies when opening or taking over a shard and when building a split's replacement segments. A k-NN shard retains its derived-source wrapper and records the selected codec as its stored-fields delegate. Existing commits remain readable, and new segments carry their own codec metadata. No existing segment is rewritten when a shard opens.

## Acceptance criteria

- AC-1: A descriptor selects each compression mode in flat and nested settings, and unspecified settings select the default.
- AC-2: Each codec writes its OpenSearch segment name and stored source reads back.
- AC-3: Each codec also works under the k-NN wrapper, with its named delegate and reconstructed source.

## S3 request budget

The setting travels in the existing descriptor. The writer changes bytes within the existing segment files without changing the number of reads or writes.

## Switch

The index opts in by choosing a Zstd or DEFLATE codec. The default remains unchanged.
