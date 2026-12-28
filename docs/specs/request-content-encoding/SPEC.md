# Compressed request bodies (`Content-Encoding: gzip | deflate`)

## Serves

Stock-client compatibility sweep, gap P-02 (high impact). Beats, Logstash, Fluent Bit and the Java client gzip bulk requests; here a gzip body was read as JSON and failed as a parse error.

## Change

The HTTP edge inflates a request body whose `Content-Encoding` is `gzip` (RFC 1952) or `deflate` (zlib, RFC 1950), streaming, before the handler sees a byte. `identity` is a no-op. Any other coding, a list of codings, or a repeated header is refused with 415.

- Inflation is chunked like every body: compressed bytes are read into the request's one pooled body buffer, inflated output goes to a second buffer of the same size (plus 64 KiB for the inflater's window) reserved from the request-body pool when the first chunk is read (429 when the pool cannot hold it). Nothing holds the whole body.
- `http.max_content_length` bounds the **compressed** bytes as before (413 before reading, from `Content-Length`) and also the **inflated** bytes (413 the moment the output passes it), so a decompression bomb cannot exceed what an uncompressed request may carry.
- A truncated stream, a bad header, a CRC or length mismatch in the gzip trailer, or bytes after the stream end is a 400 that closes the connection.
- `Body::declared_length` is `None` for a coded body (the inflated size is unknown); handlers already take that path for chunked bodies.

## Acceptance criteria

- AC-1: a gzip body (with and without optional header fields) and a deflate body read back as the original bytes, in chunks of at most one buffer, whether framed by `Content-Length` or chunked.
- AC-2: an inflated body past `http.max_content_length` is refused 413 at the byte it passes, while a body of exactly that size reads.
- AC-3: a truncated stream, a corrupt trailer (CRC and length), a bad gzip header, and trailing bytes are 400 and close the connection.
- AC-4: `identity` reads unchanged; `br`, `gzip, br`, and two `Content-Encoding` headers are 415.
- AC-5: the coded body reaches a handler through the same `next_chunk` loop as a plain one (a handler that reads a chunked body already handles it), checked through a real server with the counting handler.

## Test plan

`crates/rest/src/body_encoding_tests.rs` (unit, AC-1 to AC-3) and `crates/rest/tests/it/content_encoding.rs` (real server, AC-1 to AC-5).

## S3 request budget

None: this is request-side CPU and memory only. Idle zero.

## Memory and CPU

One extra reservation per coded request (the output buffer, one body buffer in size, plus 64 KiB for the inflater's window and tables), released at its end. Inflate runs at memory-bandwidth-class speed in pure Rust; a request pays it only if the client chose to compress.

## Switch

None: a coded body that was refused as a parse error now reads, and an uncoded body takes the same path as before. No measured downside.
