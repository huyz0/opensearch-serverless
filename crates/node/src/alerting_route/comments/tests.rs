//! Unit tests of the comment routes.

use super::*;

#[test]
fn an_id_leads_with_the_set_it_belongs_to() {
    assert_eq!(owner("mon.abc"), Some("mon"));
    assert_eq!(owner("nodot"), None);
}

#[test]
fn a_search_pins_only_a_lone_entity_id_term_or_terms() {
    assert_eq!(
        pinned(&json!({"term": {"entity_id": "a.b"}})),
        Some(vec!["a.b".to_owned()])
    );
    assert_eq!(
        pinned(&json!({"term": {"entity_id": {"value": "a.b"}}})),
        Some(vec!["a.b".to_owned()])
    );
    assert_eq!(
        pinned(&json!({"terms": {"entity_id": ["a.b", "c.d"]}})),
        Some(vec!["a.b".to_owned(), "c.d".to_owned()])
    );
    assert_eq!(pinned(&json!({"match_all": {}})), None);
    assert_eq!(pinned(&json!({"term": {"content": "x"}})), None);
}

#[test]
fn comments_equal_on_every_sort_key_keep_the_order_they_were_made_in() {
    let by = [("created_time".to_owned(), false)];
    let held = |at: usize| -> Held { (vec![Some(json!(5))], json!({"id": "z"}), (0, at)) };
    assert_eq!(order(&held(0), &held(1), &by), Ordering::Less);
    assert_eq!(order(&held(1), &held(0), &by), Ordering::Greater);
    assert_eq!(order(&held(1), &held(1), &by), Ordering::Equal);
    let later = (vec![Some(json!(6))], json!({"id": "a"}), (0, 0));
    assert_eq!(order(&held(1), &later, &by), Ordering::Less);
}

#[test]
fn the_index_name_carries_the_utc_date() {
    assert_eq!(
        index_name(1_796_601_600_000),
        ".opensearch-alerting-comments-history-2026.12.07-1"
    );
    assert_eq!(
        index_name(951_782_400_000),
        ".opensearch-alerting-comments-history-2000.02.29-1"
    );
}

#[test]
fn the_comment_budget_leaves_the_alerts_room_in_the_set() {
    assert_eq!(MAX_COMMENT_BYTES, 131_072);
    const { assert!(MAX_COMMENT_BYTES * 4 <= oss_format::MAX_ALERT_SET_BYTES) };
    assert_eq!(MAX_OWNERS, 1000);
    assert_eq!(MAX_COMMENTS, 200);
    assert_eq!(MAX_CONTENT_BYTES, 4096);
}

#[test]
fn equal_keys_list_later_made_first_when_descending() {
    let held = |at: usize| -> Held { (vec![Some(Value::from(5))], Value::Null, (0, at)) };
    let (first, second) = (held(0), held(1));
    let desc = [("created_time".to_owned(), true)];
    let asc = [("created_time".to_owned(), false)];
    assert_eq!(order(&first, &second, &desc), Ordering::Greater);
    assert_eq!(order(&first, &second, &asc), Ordering::Less);
}

#[test]
fn a_terms_pin_of_a_non_list_or_a_non_text_id_pins_nothing() {
    assert_eq!(pinned(&json!({"terms": {"entity_id": "a.b"}})), None);
    assert_eq!(pinned(&json!({"terms": {"entity_id": ["a.b", 1]}})), None);
    assert_eq!(pinned(&json!({"prefix": {"entity_id": "a"}})), None);
}

#[test]
fn a_sort_names_fields_with_an_order_and_skips_the_score() {
    let fields = |body: Value| sort_fields(&body).map_err(|e| e.status());
    assert_eq!(fields(json!({})), Ok(Vec::new()));
    assert_eq!(
        fields(json!({"sort": "created_time"})),
        Ok(vec![("created_time".to_owned(), false)])
    );
    assert_eq!(
        fields(json!({"sort": ["_score", {"created_time": "desc"}, {"user": {"order": "asc"}}]})),
        Ok(vec![
            ("created_time".to_owned(), true),
            ("user".to_owned(), false)
        ])
    );
    for refused in [
        json!({"sort": 1}),
        json!({"sort": [{"a": "asc", "b": "desc"}]}),
        json!({"sort": {"a": "sideways"}}),
    ] {
        assert_eq!(fields(refused.clone()), Err(400), "{refused}");
    }
}

#[test]
fn from_and_size_are_non_negative_integers() {
    assert_eq!(count(&json!({}), "size", 10).ok(), Some(10));
    assert_eq!(count(&json!({"size": 3}), "size", 10).ok(), Some(3));
    for bad in [
        json!({"size": -1}),
        json!({"size": "3"}),
        json!({"size": 1.5}),
    ] {
        assert!(count(&bad, "size", 10).is_err(), "{bad}");
    }
}
