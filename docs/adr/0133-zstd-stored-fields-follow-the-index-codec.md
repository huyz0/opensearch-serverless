# 0133: Zstd stored fields follow the index codec

**Status:** Accepted after independent review, 2026-12-06

## Context

The descriptor already stores the OpenSearch Zstd codec names. Serverless writers currently use LZ4 regardless of that setting. An index may prefer smaller stored fields and accept different compression and decompression costs.

## Decision

Use the Lucene Rust implementations of OpenSearch's `zstd` and `zstd_no_dict` stored-field formats at stock level 3 when explicitly selected. Retain the default for other descriptors. Reuse this choice in takeovers and split builds, and retain the k-NN wrapper with the chosen codec as its stored-fields delegate.

For `best_compression` and `zlib`, use Lucene104's existing BEST_COMPRESSION mode and keep the `Lucene104` segment name. Both aliases select that mode in stock OpenSearch.

Using a Rust-only format would introduce a segment format the OpenSearch custom-codecs plugin cannot open. Changing the default would alter CPU and space usage for every index.

## Consequences

Published segments carry the existing OpenSearch codec metadata. Stock readers need the corresponding custom-codecs plugin to open these segments. Existing segments continue to use their own codecs until a normal rewrite. No separate blob, lookup, or migration is required.
