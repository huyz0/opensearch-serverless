# 0203: A wildcard field document holds several values, joined by a byte text never holds

**Status:** Accepted after two independent design reviews (2026-12-10), briefed with the code and the options and not the conclusion; both found the framing sound and asked for the fixes now in lucene-rust PR 724.

## Context

Stock `wildcard` fields accept an array: the values are a sorted set, and a query matches a document when any value does. Our `Substring90` entry holds one BINARY doc value per document, and the writer refused a second value. Letting an entry hold several values per document through the layout (repeated doc ids in a block) would touch the flush, merge and reader paths of lucene-index and lucene-engine, and every consumer of a binary doc value.

## Decision

- The values of one document are sorted, made distinct, and joined with byte `0xFF` (`lucene_codecs::substring::VALUE_SEPARATOR`), which valid UTF-8 never contains. A document with one value is byte-identical to before, so existing segments read as before and merges and flushes copy the opaque bytes.
- Trigrams are generated per value (each with its own boundary symbols), and every matcher path tests each value alone: a document matches when any value does and a pattern never straddles two values.
- The node joins values when it builds the document (`oss-doc` `lucene/builder.rs`), and `docvalue_fields` splits them back, giving stock's sorted, distinct list.
- The largest term (32,766 bytes) now bounds the values of a document together, not each one; a longer total is refused with the immense-term error. Stock bounds each value only. This is a recorded deviation.
- No marker in the entry: a reader older than the change would read a joined value as one value. Only Rust nodes read this format; the Java shell reads it only as `compact_wildcard`, so the Java-node guard (separate change) is what keeps those readers off.

## Alternatives rejected

A real multi-valued layout (repeated doc ids in a block): the same result for a much larger change across the merge, flush and reader paths. A marker bit in the entry meta: it adds a state every reader must check and gives an older reader nothing it can act on. A length-prefixed list inside the value: grams and the block scan would have to parse it, where a separator keeps the scan unchanged.
