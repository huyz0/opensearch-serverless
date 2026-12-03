//! `bucket_script` and `bucket_selector` in `lang: expression`, checked
//! against the same scripts in Painless, which the recorded Java checks.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::parent_tests::{applied, histogram};
use super::script_tests::{parse_with, scripted};
use super::{PipelineAgg, PipelineKind};
use crate::dsl::queries::function_score_script::Lang;
use lucene_painless::ir::Constant;

/// The pipeline [`scripted`] makes, with an expression and `params` in
/// place of its Painless and its own.
fn expressed(
    kind: PipelineKind,
    source: &str,
    params: Vec<(&str, Constant)>,
    paths: &[(&str, &str)],
) -> PipelineAgg {
    let mut agg = scripted(kind, "int", paths, false);
    let script = agg.script.as_mut().expect("script");
    script.source = source.to_owned();
    script.lang = Lang::Expression;
    script.params = params.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    agg
}

// AC-9
#[test]
fn an_expression_gives_what_the_same_painless_gives() {
    let two = [("x", "s"), ("y", "_count")];
    let painless_ratio = scripted(PipelineKind::BucketScript, "ratio", &two, false);
    let mut painless_scaled = scripted(PipelineKind::BucketScript, "scaled", &[("x", "s")], false);
    painless_scaled.script.as_mut().expect("script").params =
        vec![("k".to_owned(), Constant::Int(3))];
    let painless_gt10 = scripted(PipelineKind::BucketSelector, "gt10", &[("x", "s")], false);
    for (expression, painless) in [
        (
            expressed(PipelineKind::BucketScript, "x / y", vec![], &two),
            &painless_ratio,
        ),
        (
            expressed(
                PipelineKind::BucketScript,
                "x * k",
                vec![("k", Constant::Int(3))],
                &[("x", "s")],
            ),
            &painless_scaled,
        ),
        (
            expressed(
                PipelineKind::BucketSelector,
                "x > 10",
                vec![],
                &[("x", "s")],
            ),
            &painless_gt10,
        ),
    ] {
        for gap in [false, true] {
            let body = histogram(gap, false);
            assert_eq!(
                applied(&[&expression], &body, false),
                applied(&[painless], &body, false),
                "{}",
                expression.script.as_ref().expect("script").source
            );
        }
    }
}

// AC-9
#[test]
fn an_expression_refuses_a_param_it_does_not_read_or_that_is_not_a_number() {
    for (p, message) in [
        (
            expressed(
                PipelineKind::BucketScript,
                "x",
                vec![("k", Constant::Int(3))],
                &[("x", "s")],
            ),
            "Error using x. The variable [k] does not exist in the executable expressions script.",
        ),
        (
            expressed(
                PipelineKind::BucketScript,
                "x + k",
                vec![("k", Constant::Str("a".to_owned()))],
                &[("x", "s")],
            ),
            "Error using x + k. Executable expressions scripts can only process numbers.  The variable [k] is not a number.",
        ),
        (
            expressed(PipelineKind::BucketScript, "x *", vec![], &[("x", "s")]),
            "compile error",
        ),
    ] {
        let body = histogram(false, false);
        let e = super::parent::apply(body.as_bytes(), &[&p], false).expect_err("fails");
        let f = super::script::failure_of(&e).expect("a script failure");
        assert!(f.message.contains(message), "{}", f.message);
    }
    let parsed = parse_with(
        "bucket_script",
        r#""buckets_path":{"count":"_count"},"script":{"source":"count * 1","lang":"expression"}"#,
    )
    .expect("parses");
    let s = parsed[0].script.as_ref().expect("script");
    assert_eq!((s.lang, s.source.as_str()), (Lang::Expression, "count * 1"));
}
