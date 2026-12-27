//! The sort a stock shard search carries, as the body's `sort`.

use super::convert_tests::read;

#[test]
fn a_sort_becomes_the_bodys_sort_keys_in_order() {
    use oss_reader::dsl::SortKey;
    use oss_reader::dsl::sort::{Missing, SortMode as Mode};
    use oss_transport::actions::search_shard::Value;
    use oss_transport::actions::search_shard::hit_options::{FieldSort, Sort, SortMode, SortOrder};

    let field = |name: &str, order, missing, mode| {
        Sort::Field(FieldSort {
            field: name.to_owned(),
            missing,
            order,
            mode,
            unmapped_type: None,
            numeric_type: None,
        })
    };
    let sort = [
        field(
            "n",
            Some(SortOrder::Desc),
            Value::Str("_first".to_owned()),
            Some(SortMode::Max),
        ),
        Sort::Score(SortOrder::Asc),
        field("tag", None, Value::Null, None),
        Sort::Field(FieldSort {
            field: "x".to_owned(),
            missing: Value::Long(7),
            order: Some(SortOrder::Asc),
            mode: Some(SortMode::Avg),
            unmapped_type: Some("long".to_owned()),
            numeric_type: Some("double".to_owned()),
        }),
    ];
    let got =
        super::convert::search_source_sorted(&read("request.match_all"), &sort).expect("sorted");
    assert_eq!(got.sort.len(), 4);
    let SortKey::Field {
        field,
        ascending,
        options,
        ..
    } = &got.sort[0]
    else {
        panic!("{:?}", got.sort[0]);
    };
    assert_eq!((field.as_str(), *ascending), ("n", false));
    assert_eq!(options.missing, Some(Missing::First));
    assert_eq!(options.mode, Some(Mode::Max));
    assert_eq!(got.sort[1], SortKey::Score { ascending: true });
    let SortKey::Field {
        field,
        ascending,
        options,
        ..
    } = &got.sort[2]
    else {
        panic!();
    };
    assert_eq!((field.as_str(), *ascending), ("tag", true));
    assert!(options.is_default());
    let SortKey::Field { options, .. } = &got.sort[3] else {
        panic!();
    };
    assert_eq!(options.missing, Some(Missing::Number("7".to_owned())));
    assert_eq!(options.unmapped_type.as_deref(), Some("long"));
    assert!(options.numeric_type.is_some());
    // No sort: the body's order by score.
    assert!(
        super::convert::search_source_sorted(&read("request.match_all"), &[])
            .unwrap()
            .sort
            .is_empty()
    );
}
