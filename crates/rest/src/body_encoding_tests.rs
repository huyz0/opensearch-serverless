//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;

use super::*;

fn gzip_with(builder: flate2::GzBuilder, data: &[u8]) -> Vec<u8> {
    let mut e = builder.write(Vec::new(), Compression::default());
    e.write_all(data).expect("writes");
    e.finish().expect("finishes")
}

/// Feeds `input` in pieces of `piece` bytes into an output of `out` bytes.
fn inflate(
    encoding: Encoding,
    input: &[u8],
    piece: usize,
    out: usize,
) -> Result<Vec<u8>, RestError> {
    let mut inflater = Inflater::new(encoding);
    let mut all = Vec::new();
    let mut buf = vec![0u8; out];
    for part in input.chunks(piece) {
        let mut at = 0;
        while at < part.len() {
            let (used, wrote) = inflater.step(&part[at..], &mut buf)?;
            all.extend_from_slice(&buf[..wrote]);
            at += used;
            assert!(used > 0 || wrote > 0, "every step makes progress");
        }
    }
    // What a full output buffer held back.
    loop {
        let (_, wrote) = inflater.step(&[], &mut buf)?;
        if wrote == 0 {
            break;
        }
        all.extend_from_slice(&buf[..wrote]);
    }
    assert!(inflater.finished(), "the stream ended");
    Ok(all)
}

#[test]
fn encodings_parse_by_name() {
    assert_eq!(Encoding::parse("gzip"), Some(Encoding::Gzip));
    assert_eq!(Encoding::parse(" X-Gzip "), Some(Encoding::Gzip));
    assert_eq!(Encoding::parse("Deflate"), Some(Encoding::Deflate));
    assert_eq!(Encoding::parse("identity"), Some(Encoding::Identity));
    assert_eq!(Encoding::parse(""), Some(Encoding::Identity));
    assert_eq!(Encoding::parse("br"), None);
    assert_eq!(Encoding::parse("gzip, br"), None);
}

#[test]
fn a_header_split_across_single_bytes_and_every_field_reads() {
    let data: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let full = flate2::GzBuilder::new()
        .filename("n")
        .comment("c")
        .extra(vec![9u8; 7]);
    let body = gzip_with(full, &data);
    for piece in [1, 3, 10, 4096] {
        assert_eq!(
            inflate(Encoding::Gzip, &body, piece, 64).expect("reads"),
            data,
            "piece {piece}"
        );
    }
    // Header CRC (FHCRC) is skipped: set the flag and splice two bytes after the fixed header.
    let plain = gzip_with(flate2::GzBuilder::new(), &data);
    let mut with_crc = plain[..10].to_vec();
    with_crc[3] |= 2;
    with_crc.extend_from_slice(&[0, 0]);
    with_crc.extend_from_slice(&plain[10..]);
    assert_eq!(
        inflate(Encoding::Gzip, &with_crc, 1, 64).expect("reads"),
        data
    );
    // An empty extra field has no data to skip.
    let empty_extra = gzip_with(flate2::GzBuilder::new().extra(Vec::new()), &data);
    assert_eq!(
        inflate(Encoding::Gzip, &empty_extra, 2, 64).expect("reads"),
        data
    );
}

#[test]
fn a_stream_ending_in_a_trailer_split_by_bytes_is_checked() {
    let data = b"checked".repeat(100);
    let mut e = GzEncoder::new(Vec::new(), Compression::best());
    e.write_all(&data).expect("writes");
    let body = e.finish().expect("finishes");
    assert_eq!(inflate(Encoding::Gzip, &body, 1, 5).expect("reads"), data);
    let mut flipped = body.clone();
    let n = flipped.len();
    flipped[n - 5] ^= 1;
    assert!(inflate_err(&flipped));
    flipped = body.clone();
    flipped[n - 8] ^= 1;
    assert!(inflate_err(&flipped));
}

fn inflate_err(body: &[u8]) -> bool {
    let mut inflater = Inflater::new(Encoding::Gzip);
    let mut buf = [0u8; 4096];
    let mut at = 0;
    while at < body.len() {
        match inflater.step(&body[at..], &mut buf) {
            Ok((used, _)) => at += used,
            Err(e) => return e.status() == 400 && e.closes_connection(),
        }
    }
    false
}

#[test]
fn bytes_after_the_end_of_the_stream_are_refused() {
    let mut body = gzip_with(flate2::GzBuilder::new(), b"x");
    body.push(0);
    assert!(inflate_err(&body));
}

#[test]
fn a_zlib_stream_reads_whole_and_in_pieces() {
    let data: Vec<u8> = (0..50_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(&data).expect("writes");
    let body = e.finish().expect("finishes");
    for piece in [1, 7, 4096, usize::MAX] {
        assert_eq!(
            inflate(Encoding::Deflate, &body, piece, 4096).expect("reads"),
            data,
            "piece {piece}"
        );
    }
}
