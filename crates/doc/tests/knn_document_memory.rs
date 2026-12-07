//! docs/specs/knn-vector-document AC-5: a vector of the mapping's largest dimension is read into
//! one buffer of that many floats, and what the read holds above it does not grow with it.

// ARITH: sizes of a test vector, far below overflow.
#![allow(clippy::arithmetic_side_effects)]

use oss_doc::document::{self, FieldValue};
use oss_doc::mapping::{Mapping, ParseOptions};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const MAX_DIMENSION: usize = 16_000;

fn mapping(dimension: usize) -> Mapping {
    let text = format!(
        r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":{dimension},"method":{{"name":"hnsw","engine":"lucene"}}}}}}}}"#
    );
    Mapping::parse_with(
        text.as_bytes(),
        ParseOptions {
            knn: Some(true),
            ..ParseOptions::default()
        },
    )
    .unwrap()
}

fn source(dimension: usize) -> Vec<u8> {
    use std::fmt::Write;
    // One buffer, so building it leaves no high-water mark above the read being measured.
    let mut text = String::with_capacity(dimension * 8 + 16);
    text.push_str(r#"{"v":["#);
    for i in 0..dimension {
        if i > 0 {
            text.push(',');
        }
        write!(text, "{}.5", i % 97).unwrap();
    }
    text.push_str("]}");
    text.into_bytes()
}

/// The peak above the baseline while one document of `dimension` floats is read, and the vector.
fn read(dimension: usize) -> (usize, usize) {
    let mapping = mapping(dimension);
    let body = source(dimension);
    // Warm anything a first read sets up once.
    drop(document::parse(&mapping, "1", &body).unwrap());
    let window = PeakWindow::start(&ALLOC);
    let parsed = document::parse(&mapping, "1", &body).unwrap();
    let peak = window.peak_bytes();
    let length = parsed
        .fields
        .iter()
        .find_map(|(_, v)| match v {
            FieldValue::Vector(c) => Some(c.len()),
            _ => None,
        })
        .expect("a vector");
    assert_eq!(length, dimension);
    (peak, length)
}

#[test]
fn what_a_read_holds_grows_with_the_vector_by_a_small_multiple_of_its_size() {
    // Smallest first: the allocator's maximum only rises, so each reading is the larger one so far.
    let (small, _) = read(MAX_DIMENSION / 8);
    let (large, length) = read(MAX_DIMENSION);
    let vector_bytes = length * size_of::<f32>();
    println!("peaks {small} and {large} bytes; the vector is {vector_bytes} bytes");
    assert!(
        large >= vector_bytes,
        "the vector itself is held: {large} < {vector_bytes}"
    );
    // The buffer, and the document around it, with room for it to grow once.
    assert!(
        large <= 2 * vector_bytes,
        "peak {large} over two vectors of {vector_bytes}"
    );
    assert!(
        large <= small * 8 + 16 * 1024,
        "peak grew faster than the dimension: {small} then {large}"
    );

    // The oversized source is larger than the earlier allocation window.
    let oversized = MAX_DIMENSION * 4;
    let mapping = mapping(2);
    let body = source(oversized);
    let window = PeakWindow::start(&ALLOC);
    let error = document::parse(&mapping, "1", &body).unwrap_err();
    assert_eq!(
        error.caused_by.unwrap().reason,
        format!("Vector dimension mismatch. Expected: 2, Given: {oversized}")
    );
    window
        .check_below(16 << 10)
        .expect("the invalid vector stays bounded");
}
