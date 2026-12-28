//! Tests of a collapse's group filter; compiled only under `#[cfg(test)]`.

use super::{group_filter, reads_points};
use crate::dsl::queries::More;
use crate::dsl::values::Value as DslValue;
use crate::dsl::{BoolQuery, Query};
use crate::fetch::docvalue_fields::Value;

// AC-8
#[test]
fn a_group_is_its_value_or_the_absence_of_one() {
    assert_eq!(
        group_filter("tag", Some(Value::Term(b"animal".to_vec()))),
        Query::Term {
            field: "tag".to_owned(),
            value: DslValue::Str("animal".to_owned()),
            boost: 1.0,
        }
    );
    assert_eq!(
        group_filter("year", Some(Value::Long(-2002))),
        Query::Term {
            field: "year".to_owned(),
            value: DslValue::Number("-2002".to_owned()),
            boost: 1.0,
        }
    );
    assert_eq!(
        group_filter("year", None),
        Query::Bool(Box::new(BoolQuery {
            must_not: vec![Query::More(Box::new(More::Exists {
                field: "year".to_owned(),
                boost: 1.0,
            }))],
            adjust_pure_negative: true,
            boost: 1.0,
            ..BoolQuery::default()
        }))
    );
}

#[test]
fn no_expansion_reads_no_points() {
    assert!(!reads_points(None, None));
}
