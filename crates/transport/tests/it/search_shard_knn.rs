//! The k-NN plugin's `knn` and `script_score` read from a forwarded shard
//! search: what is refused, and why. The recorded 3.10.0 requests are read
//! whole in `oss-stock-wire`'s `tests/search/knn.rs`.

use oss_transport::actions::search_shard::*;
use oss_transport::error::WireError;
use oss_transport::stream::{Input, Output};

const LIMITS: Limits = Limits {
    depth: 16,
    clauses: 1_024,
};

fn bytes(write: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 1 << 20));
    buf
}

/// A query's name, a boost of one and no `_name`.
fn head(out: &mut Output<'_>, name: &str) {
    out.string(name).unwrap();
    out.bytes(&1.0_f32.to_be_bytes()).unwrap();
    out.bool(false).unwrap();
}

/// A `script_score` over `match_all`, inline, `lang` absent, up to its
/// options.
fn script_until_options(out: &mut Output<'_>, script_type: i32) {
    head(out, "script_score");
    head(out, "match_all");
    out.vint(script_type).unwrap();
    out.bool(false).unwrap();
    out.string("knn_score").unwrap();
}

fn read(bytes: &[u8]) -> Result<Node, Refusal> {
    read_query(&mut Input::new(bytes), LIMITS)
}

#[test]
fn a_stored_script_is_refused_by_name() {
    let refused = read(&bytes(|out| script_until_options(out, 1)));
    assert!(
        matches!(refused, Err(Refusal::Unsupported("a stored script"))),
        "{refused:?}"
    );
}

#[test]
fn a_generic_value_of_another_kind_is_refused_by_name() {
    // Tag 6 is a byte array.
    let refused = read(&bytes(|out| {
        script_until_options(out, 0);
        out.byte(6).unwrap();
        out.vint(1).unwrap();
        out.byte(0).unwrap();
    }));
    assert!(
        matches!(
            refused,
            Err(Refusal::Unsupported(
                "a generic value other than a string, number, boolean, list or map"
            ))
        ),
        "{refused:?}"
    );
}

#[test]
fn generic_values_nested_past_the_bound_are_refused() {
    let refused = read(&bytes(|out| {
        script_until_options(out, 0);
        for _ in 0..9 {
            out.byte(7).unwrap();
            out.vint(1).unwrap();
        }
        out.byte(0xFF).unwrap();
    }));
    assert!(
        matches!(refused, Err(Refusal::TooLarge("generic value nesting"))),
        "{refused:?}"
    );
}

#[test]
fn script_params_that_are_not_a_map_are_refused() {
    let refused = read(&bytes(|out| {
        script_until_options(out, 0);
        out.byte(0xFF).unwrap();
        out.byte(5).unwrap();
        out.bool(true).unwrap();
    }));
    assert!(
        matches!(
            refused,
            Err(Refusal::Unsupported("script params that are not a map"))
        ),
        "{refused:?}"
    );
}

#[test]
fn a_vector_longer_than_the_bytes_is_refused_before_it_is_held() {
    let refused = read(&bytes(|out| {
        head(out, "knn");
        out.string("v").unwrap();
        out.vint(1 << 28).unwrap();
        out.bytes(&[0; 16]).unwrap();
    }));
    assert!(
        matches!(
            refused,
            Err(Refusal::Wire(WireError::Truncated {
                what: "a knn vector"
            }))
        ),
        "{refused:?}"
    );
}

/// A `script_score` whose options map one key to a list of `n` nulls, its
/// params null: `n + 3` generic values.
fn script_with_nulls(n: i32) -> Vec<u8> {
    bytes(|out| {
        script_until_options(out, 0);
        out.byte(10).unwrap();
        out.vint(1).unwrap();
        out.string("k").unwrap();
        out.byte(7).unwrap();
        out.vint(n).unwrap();
        for _ in 0..n {
            out.byte(0xFF).unwrap();
        }
        out.byte(0xFF).unwrap();
        out.bool(false).unwrap();
    })
}

#[test]
fn generic_values_are_bounded_by_count_however_few_bytes_each_takes() {
    let held = read(&script_with_nulls(65_533)).expect("at the bound");
    let Query::ScriptScore(s) = held.query else {
        panic!("a script_score");
    };
    assert!(matches!(&s.options[0].1, Generic::List(l) if l.len() == 65_533));
    let refused = read(&script_with_nulls(65_534));
    assert!(
        matches!(refused, Err(Refusal::TooLarge("generic values"))),
        "{refused:?}"
    );
}

#[test]
fn engine_method_parameters_are_refused_by_name() {
    let refused = read(&bytes(|out| {
        head(out, "knn");
        out.string("v").unwrap();
        out.vint(1).unwrap();
        out.bytes(&1.0_f32.to_be_bytes()).unwrap();
        out.bool(true).unwrap();
        out.int(3).unwrap();
        out.bool(false).unwrap(); // no filter
        out.byte(2).unwrap(); // ignore_unmapped unset
        out.bool(false).unwrap(); // max_distance
        out.bool(false).unwrap(); // min_score
        out.bool(true).unwrap(); // method_parameters
        for name in ["ef_search", "nprobes"] {
            out.string(name).unwrap();
            out.byte(0xFF).unwrap();
        }
        out.vint(1).unwrap();
        out.string("x").unwrap();
        out.byte(0xFF).unwrap();
    }));
    assert!(
        matches!(
            refused,
            Err(Refusal::Unsupported("knn engine method parameters"))
        ),
        "{refused:?}"
    );
}
