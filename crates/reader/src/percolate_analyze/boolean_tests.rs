//! The boolean cases of `QueryAnalyzerTests`; see the parent module.
//! Compiled only under `#[cfg(test)]`.

use lucene_search::BooleanQuery;

use super::*;
#[test]
fn boolean_queries() {
    let q = B::default()
        .should(t("_field", "term0"))
        .should(phrase("_field", &["term1", "term2"]))
        .should(
            B::default()
                .must(t("_field1", "term4"))
                .must(t("_field3", "term5"))
                .build(),
        )
        .build();
    check(
        &q,
        false,
        1,
        &[
            ("_field", "term0"),
            ("_field", "term1"),
            ("_field", "term2"),
            ("_field1", "term4"),
            ("_field3", "term5"),
        ],
    );
    let q = B::default()
        .should(t("_field", "_term1"))
        .should(t("_field", "_term2"))
        .should(
            B::default()
                .should(t("_field1", "_term"))
                .should(t("_field3", "_long_term"))
                .build(),
        )
        .build();
    check(
        &q,
        true,
        1,
        &[F1, F2, ("_field1", "_term"), ("_field3", "_long_term")],
    );
    // A must_not clause unverifies, whatever its position.
    let q = B::default()
        .must_not(t("_field", "_term"))
        .should(phrase("_field", &["_term1", "term2"]))
        .build();
    check(&q, false, 2, &[F1, ("_field", "term2")]);
    let q = B::default()
        .must_not(t("_field", "_term"))
        .must(all())
        .build();
    check_all(&q, false);
}

#[test]
fn boolean_minimum_should_match() {
    let q = B::default()
        .msm(2)
        .should(tq(F1))
        .should(tq(F2))
        .should(tq(F3))
        .build();
    check(&q, true, 2, &[F1, F2, F3]);
    let inner = B::default().should(tq(F1)).should(tq(F2)).build();
    let q = B::default()
        .msm(2)
        .should(inner.clone())
        .should(tq(F3))
        .build();
    check(&q, false, 2, &[F1, F2, F3]);
    let conj = |a, b| B::default().must(tq(a)).filter(tq(b)).build();
    let base = B::default().should(conj(F1, F2)).should(conj(F3, F4));
    check(
        &base.q.clone().into_b().build(),
        false,
        2,
        &[F1, F2, F3, F4],
    );
    let five = base.should(tq(F5));
    check(
        &five.q.clone().into_b().build(),
        false,
        1,
        &[F1, F2, F3, F4, F5],
    );
    check(
        &five.q.clone().into_b().msm(2).build(),
        false,
        3,
        &[F1, F2, F3, F4, F5],
    );
    check(
        &five.q.clone().into_b().msm(3).build(),
        false,
        5,
        &[F1, F2, F3, F4, F5],
    );
    let q = B::default()
        .msm(2)
        .should(inner)
        .should(B::default().msm(1).build())
        .build();
    assert!(!run(&q).verified);
}

trait IntoB {
    fn into_b(self) -> B;
}

impl IntoB for BooleanQuery {
    fn into_b(self) -> B {
        B { q: self }
    }
}

#[test]
fn exact_matches() {
    let should = |a: Clause, b: Clause| B::default().should(a).should(b).build();
    check(&should(tq(F1), tq(F2)), true, 1, &[F1, F2]);
    assert!(!run(&should(tq(F1), phrase("_field", &["_term1", "_term2"]))).verified);
    let r = run(&should(
        phrase("_field", &["_term1", "_term2"]),
        phrase("_field", &["_term3", "_term4"]),
    ));
    assert_eq!((r.verified, r.msm), (false, 2));
    let r = run(&B::default().must_not(tq(F1)).should(tq(F2)).build());
    assert_eq!((r.verified, r.msm), (false, 1));
    for msm in [2, 3] {
        let r = run(&B::default()
            .msm(msm)
            .should(tq(F1))
            .should(tq(F2))
            .should(tq(F3))
            .build());
        assert_eq!((r.verified, r.msm), (true, msm));
    }
    for required in [B::must, B::filter] {
        let r = run(&required(B::default(), tq(F1)).build());
        assert_eq!((r.verified, r.msm), (true, 1));
        let r = run(&required(required(B::default(), tq(F1)), tq(F2)).build());
        assert_eq!((r.verified, r.msm), (true, 2));
        let r = run(&required(B::default(), tq(F1)).must_not(tq(F2)).build());
        assert_eq!((r.verified, r.msm), (false, 1));
    }
    let filters = B::default().filter(tq(F1)).filter(tq(F2)).build();
    let r = run(&B::default().should(filters).should(tq(F3)).build());
    assert_eq!((r.verified, r.msm), (false, 1));
    let shoulds = B::default().should(tq(F1)).should(tq(F2)).build();
    let r = run(&B::default().should(shoulds.clone()).should(tq(F3)).build());
    assert_eq!((r.verified, r.msm), (true, 1));
    let r = run(&B::default().must(shoulds).filter(tq(F3)).build());
    assert_eq!((r.verified, r.msm), (false, 2));
    let conj = B::default().must(tq(F1)).filter(tq(F2)).build();
    let r = run(&B::default().should(conj).should(tq(F3)).build());
    assert_eq!((r.verified, r.msm), (false, 1));
}

#[test]
fn must_and_should_clauses() {
    let q = B::default().should(tq(F1)).should(tq(F2)).must(tq(F3));
    check(&q.q.clone().into_b().build(), true, 1, &[F3]);
    check(
        &q.q.clone().into_b().msm(1).build(),
        false,
        2,
        &[F1, F2, F3],
    );
    let inner = B::default().msm(2).should(tq(F1)).should(tq(F2)).build();
    check(
        &B::default().must(inner.clone()).must(tq(F3)).build(),
        true,
        3,
        &[F1, F2, F3],
    );
    check(
        &B::default().should(inner).must(tq(F3)).build(),
        true,
        1,
        &[F3],
    );
}

#[test]
fn duplicated_clauses_and_empty_queries() {
    let pair = |a, b| B::default().must(t("field", a)).must(t("field", b)).build();
    let four = [
        ("field", "value1"),
        ("field", "value2"),
        ("field", "value3"),
        ("field", "value4"),
    ];
    let q = B::default()
        .must(pair("value1", "value2"))
        .must(pair("value2", "value3"))
        .must(pair("value3", "value4"))
        .build();
    check(&q, false, 4, &four);
    let q = B::default()
        .msm(2)
        .should(pair("value1", "value2"))
        .should(pair("value2", "value3"))
        .should(pair("value3", "value4"))
        .build();
    check(&q, false, 2, &four);
    assert_eq!(run(&B::default().build()), Analysis::match_none());
    assert_eq!(run(&dis_max(Vec::new())), Analysis::match_none());
}
